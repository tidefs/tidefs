// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use std::{io::{self, Read}, path::PathBuf};
    use tidefs_canonical_frame::{overwrite_arena::Identity, DatasetId};
    use tidefs_posix_filesystem_adapter_daemon::{overwrite_mount::Mount, run_mount, MountRequest};

    fn id(value: &str) -> Result<[u8; 16], String> {
        if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("arena ID must have 32 hexadecimal digits".into());
        }
        let mut bytes = [0; 16];
        for (index, out) in bytes.iter_mut().enumerate() {
            *out = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|e| e.to_string())?;
        }
        Ok(bytes)
    }

    let args: Vec<_> = std::env::args().skip(1).collect();
    let [member, mountpoint, locks, sockets, pool_name, pool, member_id, dataset] = args.as_slice() else {
        return Err("tidefs-arena-mount <member> <mountpoint> <lock-dir> <socket-dir> <arena-qa-name> <pool-hex> <member-hex> <dataset-hex> < <32-byte-key-file>".into());
    };
    let mut key = Vec::with_capacity(33);
    io::stdin().lock().take(33).read_to_end(&mut key).map_err(|e| e.to_string())?;
    run_mount(MountRequest::OverwriteArena(Mount {
        member: PathBuf::from(member), mountpoint: PathBuf::from(mountpoint),
        locks: PathBuf::from(locks), sockets: PathBuf::from(sockets), pool_name: pool_name.clone(),
        identity: Identity { pool: id(pool)?, member: id(member_id)? }, dataset: DatasetId(id(dataset)?),
        live_write: std::env::var_os("TIDEFS_ARENA_QA_LIVE_WRITE").as_deref() == Some(std::ffi::OsStr::new("1")),
        probe_wide_write: std::env::var_os("TIDEFS_ARENA_QA_PROBE_WIDE_WRITE").as_deref() == Some(std::ffi::OsStr::new("1")),
        commit_wide_write: std::env::var_os("TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE").as_deref() == Some(std::ffi::OsStr::new("1")),
        mixed_admission: std::env::var_os("TIDEFS_ARENA_QA_MIXED_ADMISSION").as_deref() == Some(std::ffi::OsStr::new("1")),
        whole_host_post: std::env::var_os("TIDEFS_ARENA_QA_WHOLE_HOST_POST").as_deref() == Some(std::ffi::OsStr::new("1")),
        ready_mixed_probe: std::env::var_os("TIDEFS_ARENA_QA_READY_MIXED").as_deref() == Some(std::ffi::OsStr::new("1")),
        key: key.try_into().map_err(|_| "arena key must have exactly 32 bytes")?,
    }))
}

#[cfg(not(target_os = "linux"))]
fn main() { std::process::exit(1); }
