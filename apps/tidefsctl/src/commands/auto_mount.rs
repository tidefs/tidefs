// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Start the ordinary FUSE carrier on behalf of `pool create` and `pool import`.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{kill_process, Pid, Signal};

pub(super) struct AutoMount {
    pub(super) uuid: [u8; 16],
    pub(super) mountpoint: Option<PathBuf>,
    runtime: PathBuf,
    executable: PathBuf,
    remove_failed_mountpoint: bool,
}

pub(super) struct StartedOwner {
    pub(super) pid: u32,
    pub(super) read_only: bool,
}

impl AutoMount {
    pub(super) fn prepare(mountpoint: Option<&Path>) -> Result<Self, String> {
        Self::prepare_inner(mountpoint, None, true)
    }

    pub(super) fn prepare_import(
        mountpoint: Option<&Path>,
        uuid: [u8; 16],
        mount: bool,
    ) -> Result<Self, String> {
        Self::prepare_inner(mountpoint, Some(uuid), mount)
    }

    fn prepare_inner(
        mountpoint: Option<&Path>,
        imported_uuid: Option<[u8; 16]>,
        mount: bool,
    ) -> Result<Self, String> {
        if mount {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/fuse")
                .map_err(|err| {
                    format!("cannot open /dev/fuse: {err}")
                })?;
        }
        let executable =
            std::env::current_exe().map_err(|err| format!("locate tidefsctl: {err}"))?;
        let mut uuid = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut uuid))
            .map_err(|err| format!("generate pool identity: {err}"))?;
        uuid[6] = uuid[6] & 0x0f | 0x40;
        uuid[8] = uuid[8] & 0x3f | 0x80;
        let parent = Path::new("/run/tidefs/automatic-mounts");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|err| format!("create {}: {err}", parent.display()))?;
        let runtime = parent.join(super::pool::hex_guid(&uuid));
        DirBuilder::new()
            .mode(0o700)
            .create(&runtime)
            .map_err(|err| format!("create {}: {err}", runtime.display()))?;
        if !mount {
            return Ok(Self {
                uuid: imported_uuid.unwrap_or(uuid),
                mountpoint: None,
                runtime,
                executable,
                remove_failed_mountpoint: false,
            });
        }
        // Only the private runtime directory is ours to clean up. An
        // explicit pathname can name a different directory by then.
        let remove_private_mountpoint_on_failure = mountpoint.is_none();
        let mountpoint = mountpoint.map_or_else(|| runtime.join("root"), Path::to_owned);
        let prepared = (|| {
            let parent = mountpoint
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let leaf = mountpoint
                .file_name()
                .ok_or_else(|| format!("invalid mountpoint {}", mountpoint.display()))?;
            let canonical_parent = fs::canonicalize(parent)
                .map_err(|err| format!("resolve mountpoint parent {}: {err}", parent.display()))?;
            #[cfg(target_os = "linux")]
            {
                // Match foreground import: do not prepare a directory through
                // a symlinked parent that the mount preflight would refuse.
                let requested_parent = std::path::absolute(parent)
                    .map_err(|err| format!("resolve mountpoint parent {}: {err}", parent.display()))?;
                if canonical_parent != requested_parent {
                    return Err(format!("mount path is not a plain directory: {}", mountpoint.display()));
                }
            }
            let path = canonical_parent.join(leaf);
            path.to_str()
                .ok_or_else(|| format!("mountpoint {} is not valid UTF-8", path.display()))?;
            match fs::create_dir(&path) {
                Ok(()) => Ok(path),
                #[cfg(target_os = "linux")]
                Err(err)
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && imported_uuid.is_some() =>
                {
                    tidefs_posix_filesystem_adapter_daemon::live_owner::inspect_mount_directory(
                        &path, true,
                    )?;
                    Ok(path)
                }
                Err(err) => Err(format!("create mountpoint {}: {err}", path.display())),
            }
        })();
        match prepared {
            Ok(mountpoint) => Ok(Self {
                uuid: imported_uuid.unwrap_or(uuid),
                mountpoint: Some(mountpoint),
                runtime,
                executable,
                remove_failed_mountpoint: remove_private_mountpoint_on_failure,
            }),
            Err(err) => {
                let cleanup = fs::remove_dir(&runtime);
                Err(match cleanup {
                    Ok(()) => err,
                    Err(cleanup) => format!("{err}; remove {}: {cleanup}", runtime.display()),
                })
            }
        }
    }

    pub(super) fn start(
        &mut self,
        pool: &str,
        devices: &[PathBuf],
        read_only: bool,
    ) -> Result<StartedOwner, String> {
        let log_path = self.runtime.join("mount.log");
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&log_path)
            .map_err(|err| format!("open {}: {err}", log_path.display()))?;
        let mut cmd = Command::new(&self.executable);
        cmd.arg0(format!("tidefsd {pool}"))
            .args(["pool", "import", pool, "--foreground", "--expected-pool-uuid"])
            .arg(self.uuid.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
        if let Some(path) = self.mountpoint.as_ref() {
            cmd.arg("--mountpoint").arg(path);
        } else {
            cmd.arg("--no-mount");
        }
        if read_only {
            cmd.arg("--read-only");
        }
        cmd.arg("--devices")
            .args(devices)
            .env_remove("TIDEFS_PID_FILE")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone()
                    .map_err(|err| format!("clone mount log: {err}"))?,
            ))
            .stderr(Stdio::from(log));
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("start FUSE owner: {err}; log: {}", log_path.display()))?;
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Err(format!(
                        "FUSE owner exited with {status}; log: {}",
                        log_path.display()
                    ))
                }
                Ok(None) => (),
                Err(err) => {
                    let cleanup = stop_child(&mut child);
                    return Err(format!(
                        "wait for FUSE owner: {err}; {cleanup}; log: {}",
                        log_path.display()
                    ));
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let cleanup = stop_child(&mut child);
                return Err(format!(
                    "FUSE owner did not become ready; {cleanup}; log: {}",
                    log_path.display()
                ));
            }
            if let Some(effective_read_only) = super::live_owner::launched_owner_read_only(
                pool,
                self.uuid,
                pid,
                self.mountpoint.as_deref(),
                read_only,
                deadline,
            ) {
                self.remove_failed_mountpoint = false;
                return Ok(StartedOwner { pid, read_only: effective_read_only });
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for AutoMount {
    fn drop(&mut self) {
        if self.remove_failed_mountpoint {
            if let Some(path) = self.mountpoint.as_ref() {
                let _ = fs::remove_dir(path);
            }
        }
        // A nonempty runtime directory contains the startup log. Keep it.
        let _ = fs::remove_dir(&self.runtime);
    }
}

fn stop_child(child: &mut Child) -> String {
    if let Some(pid) = Pid::from_raw(child.id() as i32) {
        let _ = kill_process(pid, Signal::TERM);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return format!("FUSE owner stopped ({status})");
        }
        thread::sleep(Duration::from_millis(50));
    }
    if let Err(err) = child.kill() {
        return format!("could not stop FUSE owner: {err}");
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return format!("FUSE owner killed ({status}); verify pool state before retrying");
        }
        thread::sleep(Duration::from_millis(50));
    }
    format!(
        "could not verify FUSE owner {} exited after kill",
        child.id()
    )
}
