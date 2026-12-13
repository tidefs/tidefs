// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rustix::event::{eventfd, EventfdFlags};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};
use tidefs_guest_ring::{bind_file_peer, receive_file_handoff, FileRamWindow};
use tidefs_posix_filesystem_adapter_daemon::{
    run_named_guest, MountAuthority, MountConfig, MountRuntimeOptions,
};

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Named filesystem in POOL/FILESYSTEM form.
    target: String,
    /// Complete roster of a Pool with no live owner.
    #[arg(long, required = true, value_name = "DEVICE", num_args = 1..)]
    devices: Vec<PathBuf>,
    /// PID of the connected VMM. Pass its socket and sealed RAM on stdin.
    #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
    vmm_pid: i32,
    /// One UID in the exported namespace, not a host process identity.
    #[arg(long, default_value_t = 0)]
    guest_uid: u32,
    /// Primary GID of the exported identity. No supplementary groups.
    #[arg(long, default_value_t = 0)]
    guest_gid: u32,
    #[arg(long)]
    guest_base: u64,
    #[arg(long)]
    ram_bytes: u64,
    #[arg(long, default_value_t = 0)]
    ram_offset: u64,
    /// Further restrict the attachment; never overrides inherited read-only.
    #[arg(long)]
    read_only: bool,
}

pub(super) fn run(args: Args) -> Result<(), String> {
    let target = crate::parser::parse_dataset_target(&args.target)?;
    let window = FileRamWindow {
        guest_base: args.guest_base,
        len: args.ram_bytes,
        file_offset: args.ram_offset,
    };
    let (peer, ram) = receive_file_handoff(io::stdin(), args.vmm_pid, window)
        .map_err(|e| format!("receive VMM handoff: {e}"))?;
    let bound = bind_file_peer(peer, &ram, window)
        .map_err(|e| format!("bind VMM queues: {e}"))?
        .ok_or("VMM closed before queue setup")?;
    drop(ram);
    // QEMU STOP/GET_VRING_BASE is the clean detach. Process exit is a
    // separate crash boundary; this unused counter is not exposed to QEMU.
    let stop = File::from(
        eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(|e| e.to_string())?,
    );
    let import = tidefs_pool_import::pool_import_owned_for_filesystem_mount(
        &args.devices,
        Path::new("/run/tidefs/import"),
        args.read_only,
        None,
    )
    .map_err(|e| format!("import named Pool: {e}"))?;
    let cfg = &import.imported().config;
    let id = cfg
        .pool_uuid
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let config = MountConfig {
        backing_dir: Path::new("/run/tidefs/pools").join(id),
        mountpoint: PathBuf::new(),
        pool_name: Some(target.pool),
        pool_uuid: Some(cfg.pool_uuid),
        pool_redundancy_policy: tidefs_local_object_store::PoolRedundancyPolicy::from_label_policy(
            cfg.redundancy_policy,
        ),
        foreground: true,
        debug: false,
        read_only: args.read_only,
        rebuild_only: false,
        writeback_cache: false,
        coherency_profile: Default::default(),
        block_devices: Some(args.devices),
        import_owner: Some(import),
        dataset_path: Some(target.dataset),
        encryption: None,
        snapshot_name: None,
        mount_authority: MountAuthority::standalone(),
        runtime: MountRuntimeOptions::default(),
    };
    run_named_guest(
        config,
        (args.guest_uid, args.guest_gid),
        |_, _, dispatch| bound.serve_frames(dispatch, &stop).map(|_| ()),
    )
    .map(|_| ())
}
