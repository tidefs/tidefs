// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{prepare_mount, MountConfig, PreparedMount};
use std::io;
use tidefs_local_filesystem::SharedPoolDatasetOwner;

/// Serve one explicitly selected Pool filesystem with the same owner,
/// access probe and POSIX callbacks as the host mount. The trusted caller
/// must wait for the guest transport to release all memory before returning.
/// Pass the actual mounted dataset ID and Pool generation to the transport.
/// Return the post-close generation only after successful label export.
pub fn run_named_guest(
    config: MountConfig,
    persona: (u32, u32),
    serve: impl FnOnce(
        [u8; 16],
        u64,
        &mut dyn FnMut(&[u8], bool, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<()>,
) -> Result<u64, String> {
    serve_guest(
        config,
        persona,
        false,
        false,
        |dataset, generation, _, dispatch| serve(dataset, generation, dispatch),
    )
}

/// Serve successive Linux mounts on one LiteX attachment. The callback
/// drains the lanes before each new INIT and releases its sibling handles on return.
pub fn run_named_guest_with_owner(
    config: MountConfig,
    persona: (u32, u32),
    writable_block_sibling: bool,
    serve: impl FnOnce(
        [u8; 16],
        u64,
        &SharedPoolDatasetOwner,
        &mut dyn FnMut(&[u8], bool, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<()>,
) -> Result<u64, String> {
    serve_guest(config, persona, writable_block_sibling, true, serve)
}

fn serve_guest(
    mut config: MountConfig,
    persona: (u32, u32),
    writable_block_sibling: bool,
    remount: bool,
    serve: impl FnOnce(
        [u8; 16],
        u64,
        &SharedPoolDatasetOwner,
        &mut dyn FnMut(&[u8], bool, usize) -> io::Result<Vec<u8>>,
    ) -> io::Result<()>,
) -> Result<u64, String> {
    if config.pool_uuid.is_none()
        || config.pool_name.is_none()
        || !config.mountpoint.as_os_str().is_empty()
        || config.mount_authority.is_cluster_authorized()
        || (config.snapshot_name.is_some() && !config.read_only)
        || config.dataset_path.is_none()
        || config.block_devices.as_ref().is_none_or(Vec::is_empty)
        || config.writeback_cache
        || config.rebuild_only
        || (writable_block_sibling
            && (!config.read_only
                || config.encryption.is_some()
                || config.runtime.compression.is_some()))
    {
        return Err("named guest requires one ordinary local filesystem import".into());
    }
    let mut import = config
        .import_owner
        .take()
        .ok_or("missing exclusive Pool claim")?;
    let identity = &import.imported().config;
    if config.pool_uuid != Some(identity.pool_uuid)
        || config.pool_name.as_ref() != Some(&identity.pool_name)
    {
        import.release_for_recovery().map_err(|e| e.to_string())?;
        return Err("named guest Pool does not match the admitted import".into());
    }
    // A snapshot uses the ordinary authenticated, read-only snapshot
    // engine on the members retained by this exact import. Only a paired
    // writable volume can require a writable serving view of the Pool.
    let snapshot_pool = if config.snapshot_name.is_some() {
        match import.open_mounted_pool(
            &config.backing_dir,
            &tidefs_local_object_store::StoreOptions::default(),
            if writable_block_sibling {
                tidefs_local_object_store::pool::AdmittedPoolOpen::Writable
            } else {
                tidefs_local_object_store::pool::AdmittedPoolOpen::ReadOnly
            },
        ) {
            Ok(pool) => Some(pool),
            Err(error) => return finish(Err(error.to_string()), import.release_for_recovery()),
        }
    } else {
        None
    };
    let PreparedMount {
        adapter,
        shared_pool_owner,
        ..
    } = match prepare_mount(
        &config,
        Some(&mut import),
        snapshot_pool,
        false,
        false,
        writable_block_sibling,
    ) {
        Ok(started) => started,
        Err(error) => return finish(Err(error), import.release_for_recovery()),
    };
    let mut guest = fuser::GuestSession::new(
        adapter.for_guest_transport(),
        persona.0,
        persona.1,
        128 * 1024,
    );
    if remount {
        guest = guest.allow_remount();
    }
    let mut barrier_failed = false;
    let identity = {
        let owner = shared_pool_owner.borrow();
        let runtime = owner.pool_runtime();
        let dataset = if let Some(name) = &config.snapshot_name {
            let path = format!("{}@{name}", config.dataset_path.as_deref().unwrap());
            runtime
                .dataset_catalog()
                .snapshot_lookup(&path)
                .map(|id| *id.as_bytes())
                .map_err(|error| error.to_string())
        } else {
            Ok(owner.mounted_dataset_id())
        };
        dataset.map(|id| (id, runtime.generation()))
    };
    let (dataset, opened) = match identity {
        Ok(pin) => pin,
        Err(error) => {
            drop(guest);
            drop(shared_pool_owner);
            return finish(Err(error), import.release_for_recovery());
        }
    };
    let served = serve(
        dataset,
        opened,
        &shared_pool_owner,
        &mut |frame, forget, capacity| {
            if barrier_failed {
                return Err(io::Error::other("guest filesystem requires recovery"));
            }
            let reply = guest.dispatch(frame, forget, capacity)?;
            if !forget && frame.len() >= 40 && reply.len() >= 16 {
                let opcode = u32::from_le_bytes(frame[4..8].try_into().unwrap());
                let error = i32::from_le_bytes(reply[4..8].try_into().unwrap());
                // RELEASE, FSYNC, FLUSH, FSYNCDIR or SYNCFS failed at the storage boundary.
                // Unlike client errors, do not attempt a second implicit flush.
                if matches!(opcode, 18 | 20 | 25 | 30 | 50) && error == -libc::EIO {
                    barrier_failed = true;
                    shared_pool_owner
                        .borrow_mut()
                        .fence_external_mutation_authority();
                }
            }
            Ok(reply)
        },
    );
    // The ring, mapping, and VMM connection have all gone away. Release the
    // dispatcher's in-memory references before closing the ordinary owner.
    let needs_recovery =
        barrier_failed || served.is_err() || shared_pool_owner.borrow().mutation_requires_reopen();
    if needs_recovery {
        shared_pool_owner
            .borrow_mut()
            .fence_external_mutation_authority();
    }
    drop(guest);
    if needs_recovery {
        drop(shared_pool_owner);
        let error = served.err().map_or_else(
            || "guest filesystem requires recovery".into(),
            |e| format!("serve named guest filesystem: {e}"),
        );
        return finish(Err(error), import.release_for_recovery());
    }
    // Closing can publish another root. Sample it before releasing custody.
    let closed = {
        shared_pool_owner.close_joined_pool(std::time::Duration::from_secs(1), false)
            .map_err(|e| format!("close guest filesystem owner: {e}"))
            .and_then(|()| super::retire_mount_host(&shared_pool_owner))
            .and_then(|()| {
                let generation = shared_pool_owner.borrow().pool_runtime().generation();
                if generation < opened {
                    return Err("guest Pool generation regressed at close".to_owned());
                }
                Ok(generation)
            })
    };
    drop(shared_pool_owner);
    let result = if closed.is_ok() {
        import.export()
    } else {
        import.release_for_recovery()
    };
    finish(closed, result)
}

fn finish(
    result: Result<u64, String>,
    release: Result<(), tidefs_pool_import::ImportError>,
) -> Result<u64, String> {
    match (result, release) {
        (Ok(generation), Ok(())) => Ok(generation),
        (Ok(_), Err(e)) => Err(format!("export guest Pool: {e}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(release)) => Err(format!(
            "{e}; additionally failed to release guest Pool: {release}"
        )),
    }
}
