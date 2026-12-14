// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One admitted local dataset per private card attachment. The local
//! manager supplies identity, persona, session material and descriptors.
//! It must reserve the link before opening storage and positively confirm
//! drain. No control request or root selection is accepted over Ethernet.
use super::{io, link::Link, Block, Filesystem, Grant, Volume};
use std::path::{Path, PathBuf};
use tidefs_guest_volume::{volume_serial, StableIo};
use tidefs_local_filesystem::RootAuthenticationKey;
use tidefs_local_member::{linux_block_sectors, DatasetId};
use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
use tidefs_pool_import::{
    pool_import_owned_for_filesystem_mount, pool_import_owned_for_named_fixed_roster,
    PoolImportOwner,
};
use tidefs_pool_runtime::{PoolRuntime, PoolVolume};
use tidefs_posix_filesystem_adapter_daemon::{
    run_named_guest, MountAuthority, MountConfig, MountRuntimeOptions,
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

struct Disk {
    volume: PoolVolume,
    runtime: PoolRuntime,
}

impl Volume for Disk {
    fn read_only(&self) -> bool {
        self.volume.export_read_only()
    }
    fn capacity(&self) -> u64 {
        self.volume.geometry().capacity_bytes
    }
    fn generation(&self) -> u64 {
        self.runtime.generation()
    }
    fn discard(&mut self, first: u64, blocks: u64) -> io::Result<()> {
        self.volume
            .plan_bounded_local_zero(first, blocks, false)
            .stage_under_owner(&self.runtime)
            .map_err(io::Error::other)?;
        self.flush()
    }
    fn write_zeroes(&mut self, at: u64, len: usize) -> io::Result<()> {
        let first = at / BLOCK as u64;
        let skip = (at % BLOCK as u64) as usize;
        if skip == 0 && len % BLOCK == 0 {
            self.volume
                .plan_bounded_local_zero(first, (len / BLOCK) as u64, true)
                .stage_under_owner(&self.runtime)
                .map_err(io::Error::other)?;
        } else {
            // Hold the sole writer while replacing both edges in one edit.
            let mut window = self
                .volume
                .read_blocks(&self.runtime, first, (skip + len).div_ceil(BLOCK) as u64)
                .map_err(io::Error::other)?;
            window[skip..skip + len].fill(0);
            self.volume
                .write_blocks_preserving_zero_mappings(&self.runtime, first, &window)
                .map_err(io::Error::other)?;
        }
        self.flush()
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
        // mediated_request has checked the whole sector range. The private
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

    fn disk(&self, owner: &mut PoolImportOwner, view: AdmittedPoolOpen) -> io::Result<Disk> {
        let pool = owner
            .open_fixed_roster_pool(self.metadata, &StoreOptions::default(), view)
            .map_err(error)?;
        let runtime = PoolRuntime::open(pool).map_err(error)?;
        self.check(&runtime)?;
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
        Ok(Disk { volume, runtime })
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
            self.confirm_recovery(&probe.runtime)?;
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
        let cfg = &owner.imported().config;
        let config = MountConfig {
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
        };
        run_named_guest(config, persona, |dataset, generation, dispatch| {
            if dataset != self.dataset || generation < floor {
                return Err(error("filesystem changed during open"));
            }
            let grant = ready(generation)?;
            if grant.generation != generation {
                return Err(error("wrong filesystem grant"));
            }
            let mut file = Filesystem::new(grant);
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
            if !file.finished() {
                return Err(error("incomplete filesystem handback"));
            }
            Ok(())
        })
        .map_err(error)
    }
}
