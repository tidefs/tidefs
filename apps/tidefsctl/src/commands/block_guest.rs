// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tidefs_block_volume_adapter_core::BlockVolumeCompletionClass::Completed;
use tidefs_block_volume_adapter_daemon::signal_shutdown::install_signal_shutdown_thread;
use tidefs_block_volume_adapter_daemon::storage_backend::{
    BlockVolumeStorageBackend, PoolVolumeBackend,
};
use tidefs_guest_block::{check_writer_socket, ReservedBlockSocket, StableIo};
use tidefs_local_member::DatasetId;
use tidefs_local_object_store::StoreOptions;
use tidefs_pool_scan::{scan_labels, PoolAssembler};

const BLOCK: usize = 4096;

struct GuestVolume<'a> {
    backend: PoolVolumeBackend,
    stop: &'a AtomicBool,
    write_barrier_failed: bool,
}

fn block(at: u64, len: usize) -> io::Result<usize> {
    if at % BLOCK as u64 != 0 || len != BLOCK {
        return Err(io::Error::other("expected an aligned 4 KiB request"));
    }
    usize::try_from(at / BLOCK as u64).map_err(io::Error::other)
}

impl StableIo for GuestVolume<'_> {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let read = self
            .backend
            .read_blocks(block(at, len)?, 1, BLOCK)
            .map_err(|error| io::Error::other(error.to_string()))?;
        match (read.completion_class, read.payload) {
            (Completed, Some(bytes)) if bytes.len() == len => bytes
                .into_unhosted_bytes()
                .map_err(|_| io::Error::other("guest read retained a hosted delivery charge")),
            _ => Err(io::Error::other("Pool read did not return data")),
        }
    }

    fn write_at(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        let write = self
            .backend
            .write_blocks(block(at, bytes.len())?, bytes, BLOCK)
            .map_err(|error| io::Error::other(error.to_string()))?;
        if write.completion_class != Completed {
            return Err(io::Error::other("Pool refused write admission"));
        }
        // Unlike ublk, this transport promises durable completion of every
        // write, even if the guest never submits a separate Linux flush.
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.backend.flush().map(|_| ()).map_err(|error| {
            // Do not retry or publish dirty data during close after a failed
            // barrier. The next local importer must recover from the media.
            self.write_barrier_failed = true;
            self.stop.store(true, Ordering::Release);
            io::Error::other(error.to_string())
        })
    }
}

pub(super) fn run(raw_target: &str, devices: &[PathBuf], socket: PathBuf) -> Result<(), String> {
    let target = crate::parser::parse_dataset_target(raw_target)?;
    let socket = check_writer_socket(socket).map_err(|e| format!("socket: {e}"))?;
    let labels = scan_labels(devices).map_err(|e| format!("scan Pool devices: {e}"))?;
    let config = PoolAssembler::assemble(&labels, None)
        .map_err(|e| format!("assemble Pool devices: {e}"))?;
    if config.pool_name != target.pool {
        return Err("member devices do not belong to the requested Pool".into());
    }
    let meta = super::super::offline_pool::prepare_metadata_dir(&config.pool_uuid)?;
    let stop = Arc::new(AtomicBool::new(false));
    let _signal = install_signal_shutdown_thread("block guest", Arc::clone(&stop))?;
    // The local backend owns all I/O in this process and lends no reusable
    // kernel block device or provider FD to its peer. Never recover a stale
    // ublk carrier claim as an ordinary guest owner.
    let mut owner = tidefs_pool_import::pool_import_owned_for_named_fixed_roster(
        devices,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        &target.pool,
    )
    .map_err(|e| format!("import Pool: {e}"))?;
    let options = StoreOptions::default();
    let mut withhold_export = false;
    use tidefs_local_object_store::pool::AdmittedPoolOpen;
    let served = (|| {
        let (id, readonly) = {
            let probe = super::open_fixed_roster_pool(
                &mut owner, &meta, &options, AdmittedPoolOpen::VolumeProbe,
            )
            .map_err(|e| format!("inspect canonical Pool: {e}"))?;
            let volume = probe
                .open_volume_export(&target.dataset)
                .map_err(|e| e.to_string())?;
            (volume.dataset_id(), volume.export_read_only())
        };
        // A path precheck cannot exclude another listener. Retain the
        // private socket before writable open can recover Pool media.
        let socket = ReservedBlockSocket::bind(&socket).map_err(|e| format!("socket: {e}"))?;
        let runtime = super::open_fixed_roster_pool(
            &mut owner,
            &meta,
            &options,
            if readonly { AdmittedPoolOpen::ReadOnly } else { AdmittedPoolOpen::Writable },
        )
        .map_err(|e| format!("open canonical Pool: {e}"))?;
        let backend = PoolVolumeBackend::open_standalone(runtime, &target.dataset, false)
            .map_err(|e| format!("open named volume: {e}"))?;
        if backend.dataset_id() != *id.as_bytes() || backend.is_read_only() != readonly {
            return Err("Pool volume identity or access changed during open".into());
        }
        let geometry = backend.geometry();
        let bytes = geometry
            .capacity_bytes()
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| tidefs_local_member::linux_block_sectors(*n).is_some())
            .ok_or("volume capacity does not fit the guest block device")?;
        if geometry.block_size_bytes != BLOCK {
            return Err("expected a 4 KiB block volume".into());
        }
        if !readonly {
            owner
                .activate_admitted_labels()
                .map_err(|e| format!("activate Pool labels: {e}"))?;
        }
        let mut io = GuestVolume {
            backend,
            stop: &stop,
            write_barrier_failed: false,
        };
        let result = socket.serve(
            (config.pool_uuid, DatasetId(*id.as_bytes())),
            bytes,
            !readonly,
            &mut io,
            &stop,
        );
        withhold_export = io.write_barrier_failed;
        if withhold_export {
            return Err("canonical write barrier failed; Pool requires recovery".into());
        }
        result.map_err(|e| format!("serve guest block: {e}"))
    })();
    // The ring, mapping, socket, volume pin and Pool runtime are gone before
    // export. After a failed barrier drop only the process's claim. No
    // clean labels or further writes: the next importer must recover.
    if withhold_export {
        return match owner.release_for_recovery() {
            Ok(()) => served,
            Err(error) => served.map_err(|served_error| {
                format!("{served_error}; additionally failed to release Pool claim: {error}")
            }),
        };
    }
    let exported = owner.export();
    match (served, exported) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) => Err(format!("export Pool: {error}")),
        (Err(error), export) => Err(super::combine_export_error(error, export)),
    }
}
