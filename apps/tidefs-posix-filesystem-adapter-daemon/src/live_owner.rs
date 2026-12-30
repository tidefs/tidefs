// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Userspace live-pool owner endpoint.
//!
//! This is the FUSE-session side of the imported-pool authority boundary:
//! pool-name commands talk to the runtime that owns cached state instead of
//! reopening devices or metadata directories behind it.
//! When a client knows the pool UUID, the request carries it and this owner
//! must prove the UUID matches before serving live cached state.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::coherency_profile::CoherencyProfile;
use crate::fuse_vfs_adapter::CacheSampleError;
use crate::getattr_cache::{GetattrActivity, GetattrSample};
use crate::read_cache::{ReadCacheReport, ReadCacheSample, ReadCacheStats};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use serde::{Deserialize, Serialize};
use serde_json::json;
#[cfg(feature = "block-volume")]
use tidefs_block_volume_adapter_daemon::storage_backend::{
    PoolVolumeBackend, PoolVolumeSnapshotSummary, SharedPoolRuntime,
};
#[cfg(feature = "block-volume")]
use tidefs_block_volume_adapter_daemon::ublk_control_open::{
    check_attached_export_host, run_attached_ublk_device, validate_named_export_queues,
    validate_ublk_drain_deadline,
    NamedUblkError, QueueWaker, StandaloneExportRequest,
};
use tidefs_dataset_lifecycle::{DatasetCatalog, DatasetType};
#[cfg(target_os = "linux")]
use tidefs_local_filesystem::vfs_engine_impl::check_live_automatic_filesystem_create;
use tidefs_local_filesystem::SharedPoolDatasetOwner;
use tidefs_local_object_store::pool::{PoolHealth, PoolMemberStatus, PoolTopologyStatus};
use tidefs_vfs_engine::{
    ByteUnits, LivePoolAdminArg, LivePoolAdminArgs, LivePoolAdminCommand, LivePoolAdminError,
    LivePoolAdminOutput, LivePoolAdminRequest, LivePoolAdminResponse, VfsEngineStatFs,
    LIVE_POOL_ADMIN_PROTOCOL_VERSION, MAX_LIVE_POOL_ADMIN_REQUEST_BYTES,
};
#[cfg(test)]
use tidefs_vfs_engine::{LivePoolAdminErrorKind, LivePoolAdminResponseBody};

#[cfg(target_os = "linux")]
const FUSE_ADMIN_DRAIN_WAIT: Duration = Duration::from_secs(1);

pub type LiveOwnerEngine = Arc<Mutex<Box<dyn VfsEngineStatFs + Send>>>;

#[derive(Clone)]
enum LiveOwnerAdmin {
    Fuse {
        engine: LiveOwnerEngine,
        dataset_replacement: crate::fuse_vfs_adapter::DatasetReplacementHandle,
        pool_owner: SharedPoolDatasetOwner,
        cache_host_admission: (&'static str, Option<&'static str>),
        #[cfg(feature = "block-volume")]
        local_shutdown_needs_safe_stop: bool,
    },
    #[cfg(feature = "block-volume")]
    StandaloneBlock { runtime: SharedPoolRuntime },
}

#[derive(Clone, Debug)]
pub struct LiveOwnerConfig {
    pub pool_name: String,
    pub pool_uuid: [u8; 16],
    pub backing_dir: PathBuf,
    pub mountpoint: PathBuf,
    pub runtime_dir: PathBuf,
    pub read_only: bool,
    pub rebuild_only: bool,
}

/// Maximum encoded size of an `owner.json` discovery record.
pub const MAX_LIVE_OWNER_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveOwnerManifest {
    pub protocol: String,
    pub owner_kind: String,
    pub pool_name: String,
    pub pool_uuid: String,
    pub pid: u32,
    pub backing_dir: String,
    pub mountpoint: String,
    pub socket_path: String,
    pub read_only: bool,
    #[serde(default)]
    pub rebuild_only: bool,
    // Let a watch pin this counter series before its first poll. This
    // tag is not the Pool identity and does not authorize requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_import_id: Option<String>,
}

pub struct LiveOwnerHandle {
    shutdown: Arc<AtomicBool>,
    export_completion: PoolExportCompletion,
    #[cfg(feature = "block-volume")]
    block_export: SharedBlockExport,
    join: Option<JoinHandle<()>>,
    endpoint: Option<LiveOwnerEndpoint>,
}

struct LiveOwnerEndpoint {
    socket_path: PathBuf,
    manifest_path: PathBuf,
}

impl LiveOwnerHandle {
    #[cfg(target_os = "linux")]
    pub(crate) fn refill_wake(&self) -> Option<tidefs_local_object_store::pool::transactions::RefillWake> {
        self.export_completion.state.local_shutdown_wake.clone()
    }

    pub(crate) fn wait_for_shutdown_or_tick(&self, timeout: Duration, pressure: impl Fn() -> bool) {
        if let Some((gate, ready)) = self.export_completion.state.local_shutdown_wake.as_deref() {
            // Low runway and local admin shutdown share one management
            // loop. Neither predicate can be missed on entry into sleep.
            let (_guard, _) = ready
                .wait_timeout_while(gate.lock().unwrap(), timeout, |_| {
                    !self.shutdown.load(Ordering::Acquire) && !pressure()
                })
                .unwrap();
        } else {
            thread::park_timeout(timeout);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn poll_managed_root(&self) {
        let Some(mounts) = &self.export_completion.state.secondary else { return };
        let Ok(mounts) = mounts.try_lock() else { return };
        // A requested unmount holds the inventory lock through removal.
        // Normal external unmount may leave a managed owner available;
        // a failed root session always requires teardown.
        if mounts.mounts.iter().any(|mount| {
            mount.primary
                && (mount.session.carrier_failed() || (mounts.exit_on_unmount && mount.session.finished()))
        }) {
            self.shutdown.store(true, Ordering::Release);
        }
    }

    /// Drain the carriers once the mounted owner is shutting down.
    pub fn drain_carriers(&self) -> Result<(), String> {
        // The block carrier shares this owner's filesystem runtime. Return
        // custody before the primary closes it, even if a FUSE unmount failed.
        #[cfg(feature = "block-volume")]
        let block_result = {
            stop_active_block_exports(&self.block_export);
            wait_for_block_export_stop(&self.block_export)
        };
        #[cfg(not(feature = "block-volume"))]
        let block_result = Ok(());

        // Stop sibling exporters before asking a FUSE callback to take
        // the final publication turn. Still settle every stopped carrier.
        let secondary_result = self.export_completion.drain_registered_filesystems();
        combine_completion_results(secondary_result, block_result)
    }

    #[cfg(feature = "block-volume")]
    pub fn standalone_disk_serving(&self, device: u32) {
        let original = self.block_export.original.as_deref().expect("standalone owner has an original disk");
        note_block_export_serving(&self.block_export, original, &self.shutdown, device);
    }

    /// Return all standalone carrier and admin custody before changing labels.
    #[cfg(feature = "block-volume")]
    pub fn drain_standalone(&self) -> Result<(), String> {
        stop_active_block_exports(&self.block_export);
        let original = self.block_export.original.as_deref().expect("standalone owner has an original disk");
        clear_block_export(&self.block_export, original, &self.shutdown, None);
        self.export_completion.state.standalone_admin.close_and_wait();
        wait_for_block_export_stop(&self.block_export)
    }

    /// Retire the shared names before releasing the Pool claim. Accepted
    /// clients can still receive their reply on the connected socket.
    pub fn retire_endpoint(&mut self) -> Result<(), String> {
        self.endpoint.take().map_or(Ok(()), |endpoint| {
            cleanup_endpoint_result(&endpoint.socket_path, &endpoint.manifest_path)
        })
    }

    /// Reply to already connected export clients after carrier teardown and
    /// Pool ownership release, without touching the successor's paths.
    pub fn complete_export(&self, result: Result<(), String>) {
        debug_assert!(self.endpoint.is_none());
        self.export_completion.complete(result);
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for LiveOwnerHandle {
    fn drop(&mut self) {
        self.export_completion.complete(Err(
            "live owner dropped before Pool export completion was published".to_string(),
        ));
        self.shutdown.store(true, Ordering::Release);
        #[cfg(feature = "block-volume")]
        stop_active_block_exports(&self.block_export);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = self.retire_endpoint();
    }
}

#[derive(Clone)]
struct PoolExportCompletion {
    state: Arc<PoolExportCompletionState>,
}

// The shutdown flag closes dispatch, not the lifetime of work admitted before
// it was set. Count that work through its last use of the owner runtime.
#[cfg(feature = "block-volume")]
#[derive(Default)]
struct StandaloneAdminActivity {
    state: Mutex<StandaloneAdminState>,
    idle: Condvar,
}

#[cfg(feature = "block-volume")]
#[derive(Default)]
struct StandaloneAdminState {
    closed: bool,
    active: usize,
}

#[cfg(feature = "block-volume")]
impl StandaloneAdminActivity {
    fn admit(&self, shutdown: &AtomicBool) -> Option<StandaloneAdminRequest<'_>> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed || shutdown.load(Ordering::Acquire) {
            return None;
        }
        state.active += 1;
        Some(StandaloneAdminRequest(self))
    }

    fn close_and_wait(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.closed = true;
        drop(
            self.idle
                .wait_while(state, |state| state.active != 0)
                .unwrap_or_else(|p| p.into_inner()),
        );
    }
}

#[cfg(feature = "block-volume")]
struct StandaloneAdminRequest<'a>(&'a StandaloneAdminActivity);

#[cfg(feature = "block-volume")]
impl Drop for StandaloneAdminRequest<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        state.active -= 1;
        if state.closed && state.active == 0 {
            self.0.idle.notify_one();
        }
    }
}

#[cfg(feature = "block-volume")]
struct StandaloneExport {
    requests: std::sync::mpsc::Sender<StandaloneExportRequest>,
    waker: Option<QueueWaker>,
}

struct PoolExportCompletionState {
    result: Mutex<Option<Result<(), String>>>,
    ready: Condvar,
    local_shutdown_wake: Option<Arc<(Mutex<()>, Condvar)>>,
    #[cfg(feature = "block-volume")]
    standalone_stop: Option<Mutex<StandaloneExport>>,
    #[cfg(feature = "block-volume")]
    standalone_admin: StandaloneAdminActivity,
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    standalone_named_packs: Option<tidefs_block_volume_adapter_daemon::storage_backend::NamedPackControl>,
    #[cfg(target_os = "linux")]
    secondary: Option<Arc<Mutex<SecondaryFilesystemMounts>>>,
}

impl PoolExportCompletion {
    fn drain_registered_filesystems(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(mounts) = &self.state.secondary {
            let mut mounts = mounts
                .lock()
                .map_err(|_| "secondary filesystem mount lock poisoned".to_string())?;
            let unmount_result = mounts.unmount_all(None);
            return combine_completion_results(mounts.close_result(), unmount_result);
        }
        Ok(())
    }

    fn new() -> Self {
        Self {
            state: Arc::new(PoolExportCompletionState {
                result: Mutex::new(None),
                ready: Condvar::new(),
                local_shutdown_wake: None,
                #[cfg(feature = "block-volume")]
                standalone_stop: None,
                #[cfg(feature = "block-volume")]
                standalone_admin: StandaloneAdminActivity::default(),
                #[cfg(all(feature = "block-volume", target_os = "linux"))]
                standalone_named_packs: None,
                #[cfg(target_os = "linux")]
                secondary: None,
            }),
        }
    }

    fn for_fuse_mount(
        mountpoint: Option<&Path>,
        primary: &SharedPoolDatasetOwner,
        root_policy: Option<ManagedRootPolicy>,
        exit_on_unmount: bool,
        initial: Option<SecondaryFilesystemMount>,
    ) -> Result<Self, String> {
        let mut completion = Self::new();
        let state = Arc::get_mut(&mut completion.state).expect("new export completion is private");
        state.local_shutdown_wake = Some(Arc::new((Mutex::new(()), Condvar::new())));
        #[cfg(target_os = "linux")]
        {
            let primary_mount = mountpoint.map(FuseExportUnmount::capture).transpose()?;
            let registry = Arc::new_cyclic(|this| {
                let mut mounts = SecondaryFilesystemMounts {
                    primary: primary.clone(),
                    primary_mount,
                    root_policy,
                    exit_on_unmount,
                    mounts: Vec::new(),
                    startup_closes: Vec::new(),
                    pressure: this.clone(),
                    next_donor: 0,
                    retired: RetiredCacheActivity { reads: Some(ReadCacheStats::default()), attrs: Some(GetattrActivity::default()) },
                    first_close_error: None,
                };
                if let Some(mount) = initial {
                    mounts.attach(mount);
                }
                Mutex::new(mounts)
            });
            state.secondary = Some(registry);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (mountpoint, primary, root_policy, exit_on_unmount, initial);
        Ok(completion)
    }

    fn accept_shutdown(&self, shutdown: &AtomicBool) {
        if let Some((gate, ready)) = self.state.local_shutdown_wake.as_deref() {
            // Serialize publication with entry into the idle wait. The
            // caller only gets here after the ordinary shutdown checks.
            let _guard = gate.lock().unwrap();
            shutdown.store(true, Ordering::Release);
            ready.notify_one();
        } else {
            shutdown.store(true, Ordering::Release);
        }
    }

    /// For local FUSE, return the mountpoint checked by export preflight.
    /// An empty path means no primary was observed; None keeps the existing
    /// locator for owners outside the Linux mount registry.
    fn request_shutdown(&self, shutdown: &AtomicBool) -> Result<Option<String>, String> {
        #[cfg(feature = "block-volume")]
        if let Some(stop) = &self.state.standalone_stop {
            let stop = stop.try_lock().map_err(|error| match error {
                std::sync::TryLockError::WouldBlock => {
                    "another block export request is in progress"
                }
                std::sync::TryLockError::Poisoned(_) => "block export request lock poisoned",
            })?;
            if shutdown.load(Ordering::Acquire) {
                return Ok(None);
            }
            let (response, received) = std::sync::mpsc::channel();
            stop.requests.send(response)
                .map_err(|_| "ublk queue is not serving")?;
            if let Some(waker) = &stop.waker {
                waker.notify();
            }
            return received
                .recv()
                .map_err(|_| "ublk queue stopped before deciding export")?
                .map_err(|error| error.to_string())
                .map(|()| None);
        }
        #[cfg(target_os = "linux")]
        if let Some(mounts) = &self.state.secondary {
            let mut mounts = mounts.lock().map_err(|_| "filesystem mount lock poisoned")?;
            if shutdown.load(Ordering::Acquire) {
                return Err("pool owner is shutting down".to_string());
            }
            let mountpoint = mounts
                .check_export_mounts()?
                .map_or_else(String::new, |path| path.display().to_string());
            // Serialize export and attachment even when there is no primary FUSE session.
            let before = mounts.mounts.len();
            let result = mounts.unmount_all(Some(Instant::now() + FUSE_ADMIN_DRAIN_WAIT))
                .and_then(|()| match &mounts.primary_mount {
                    Some(primary) => primary.unmount(false),
                    None => Ok(()),
                });
            if let Err(error) = result {
                // Count registry entries retired by this attempt, not clean
                // closes. A failed close remains part of the diagnostic.
                let retired = before - mounts.mounts.len();
                let error = match mounts.close_result() {
                    Ok(()) => error,
                    Err(close) => format!("{close}; additionally {error}"),
                };
                return Err(if retired == 0 {
                    error
                } else {
                    let noun = if retired == 1 { "mount" } else { "mounts" };
                    format!(
                        "{error}; this export already removed {retired} filesystem {noun} from the owner's registry; shutdown was not requested",
                    )
                });
            }
            self.accept_shutdown(shutdown);
            return Ok(Some(mountpoint));
        }
        self.accept_shutdown(shutdown);
        Ok(None)
    }

    fn complete(&self, result: Result<(), String>) {
        let Ok(mut state) = self.state.result.lock() else {
            return;
        };
        if state.is_none() {
            *state = Some(result);
            self.state.ready.notify_all();
        }
    }

    fn wait(&self) -> Result<(), String> {
        let mut state = self
            .state
            .result
            .lock()
            .map_err(|_| "Pool export completion lock poisoned".to_string())?;
        while state.is_none() {
            state = self
                .state
                .ready
                .wait(state)
                .map_err(|_| "Pool export completion wait lock poisoned".to_string())?;
        }
        state.as_ref().expect("completion checked above").clone()
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct FuseExportUnmount {
    path: PathBuf,
    identity: FuseMountIdentity,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FuseMountIdentity {
    id: u64,
    device: (u32, u32),
}

#[cfg(target_os = "linux")]
struct MountInfoRow<'a> {
    id: u64,
    parent: u64,
    device: &'a [u8],
    path: &'a [u8],
    kind: &'a [u8],
}

#[cfg(target_os = "linux")]
fn mountinfo_rows(table: &[u8]) -> impl Iterator<Item = MountInfoRow<'_>> {
    table.split(|byte| *byte == b'\n').filter_map(|row| {
        let mut fields = row.split(|byte| *byte == b' ');
        let id = mountinfo_number(fields.next()?)?;
        let parent = mountinfo_number(fields.next()?)?;
        let device = fields.next()?;
        let path = fields.nth(1)?;
        fields.find(|field| *field == b"-")?;
        Some(MountInfoRow { id, parent, device, path, kind: fields.next()? })
    })
}

#[cfg(target_os = "linux")]
fn is_fuse_type(kind: &[u8]) -> bool {
    kind == b"fuse" || kind.starts_with(b"fuse.")
}

#[cfg(target_os = "linux")]
fn mountinfo_number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

#[cfg(target_os = "linux")]
fn mountinfo_device(field: &[u8]) -> Option<(u32, u32)> {
    let mut parts = field.splitn(2, |byte| *byte == b':');
    Some((mountinfo_number(parts.next()?)?, mountinfo_number(parts.next()?)?))
}

#[cfg(target_os = "linux")]
impl FuseExportUnmount {
    fn capture(path: &Path) -> Result<Self, String> {
        let path = path
            .canonicalize()
            .map_err(|e| format!("resolve FUSE mount for export: {e}"))?;
        let identity = Self::visible_mount(&path)?;
        Ok(Self { path, identity })
    }

    fn is_visible_for_report(&self) -> bool {
        let Ok(table) = fs::read("/proc/self/mountinfo") else { return false; };
        self.is_visible_in_inventory(&mountinfo_rows(&table).collect::<Vec<_>>())
    }

    fn is_visible_in_inventory(&self, rows: &[MountInfoRow<'_>]) -> bool {
        let escaped = Self::mountinfo_path(&self.path);
        let mut matches = rows.iter().filter(|row| row.path == escaped);
        let Some(row) = matches.next() else { return false; };
        if matches.next().is_some() || !is_fuse_type(row.kind) || row.id != self.identity.id
            || mountinfo_device(row.device) != Some(self.identity.device)
        {
            return false;
        }
        Self::ancestry_visible(row, rows)
    }

    fn ancestry_visible<'a>(mut row: &'a MountInfoRow<'a>, rows: &'a [MountInfoRow<'a>]) -> bool {
        // A mount below an overmounted directory can still appear in
        // mountinfo. On each step to the root, a sibling mounted on an
        // earlier component would intercept lookup before it reached us.
        // A self-parented namespace root is the parent, not a sibling.
        for _ in rows {
            if row.id == row.parent {
                return row.path == b"/";
            }
            if rows.iter().any(|other| {
                other.parent == row.parent && other.id != row.id && other.id != row.parent
                    && (other.path == b"/" || other.path == row.path
                        || row.path.strip_prefix(other.path).is_some_and(|tail| tail.starts_with(b"/")))
            }) {
                return false;
            }
            match rows.iter().find(|candidate| candidate.id == row.parent) {
                Some(parent) => row = parent,
                // The namespace root's parent may not be in mountinfo.
                None => return row.path == b"/",
            }
        }
        false
    }

    fn visible_mount(path: &Path) -> Result<FuseMountIdentity, String> {
        let table = fs::read("/proc/self/mountinfo").map_err(|e| format!("read mountinfo: {e}"))?;
        Self::mount_from_table(path, &table)
    }

    fn mountinfo_path(path: &Path) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;

        let mut escaped = Vec::new();
        for &byte in path.as_os_str().as_bytes() {
            match byte {
                b' ' => escaped.extend_from_slice(b"\\040"),
                b'\t' => escaped.extend_from_slice(b"\\011"),
                b'\n' => escaped.extend_from_slice(b"\\012"),
                b'\\' => escaped.extend_from_slice(b"\\134"),
                byte => escaped.push(byte),
            }
        }
        escaped
    }

    fn path_is_mountpoint(path: &Path) -> Result<bool, String> {
        let escaped = Self::mountinfo_path(path);
        let table = fs::read("/proc/self/mountinfo").map_err(|e| format!("read mountinfo: {e}"))?;
        Ok(table.split(|byte| *byte == b'\n').any(|line| {
            line.split(|byte| *byte == b' ').nth(4) == Some(escaped.as_slice())
        }))
    }

    fn mount_from_table(path: &Path, table: &[u8]) -> Result<FuseMountIdentity, String> {
        let escaped = Self::mountinfo_path(path);
        let mut rows = mountinfo_rows(table).filter(|row| row.path == escaped);
        let identity = rows.next().and_then(|row| {
            if !is_fuse_type(row.kind) || rows.next().is_some() {
                return None;
            }
            Some(FuseMountIdentity { id: row.id, device: mountinfo_device(row.device)? })
        });
        identity.ok_or_else(|| format!("{} is not a single visible FUSE mount", path.display()))
    }

    /// Return whether the captured mount is still present and reachable.
    /// Refuse aliases, replacements, and covered paths without detaching anything.
    fn check_visible_mount(&self, rows: &[MountInfoRow<'_>]) -> Result<bool, String> {
        let escaped = Self::mountinfo_path(&self.path);
        let mut present = None;
        let mut replaced = false;
        for row in rows {
            // Bind mounts of the whole filesystem or a subtree have the
            // same superblock device, not necessarily the same mount ID.
            if is_fuse_type(row.kind) && mountinfo_device(row.device) == Some(self.identity.device) {
                if row.path != escaped || row.id != self.identity.id {
                    return Err(format!(
                        "FUSE mount at {} also appears at {}; remove the alias before unmounting",
                        self.path.display(), String::from_utf8_lossy(row.path),
                    ));
                }
                present = Some(row);
            } else if row.path == escaped {
                replaced = true;
            }
        }
        if replaced {
            return Err(format!(
                "FUSE mount at {} was replaced; unmount the replacement before retrying",
                self.path.display()
            ));
        }
        if let Some(row) = present {
            if !Self::ancestry_visible(row, rows) {
                return Err(format!(
                    "FUSE mount at {} is hidden by an ancestor mount; remove the cover before retrying",
                    self.path.display()
                ));
            }
        }
        Ok(present.is_some())
    }

    fn unmount(&self, allow_absent: bool) -> Result<(), String> {
        let table = fs::read("/proc/self/mountinfo").map_err(|e| format!("read mountinfo: {e}"))?;
        let rows: Vec<_> = mountinfo_rows(&table).collect();
        if !self.check_visible_mount(&rows)? {
            // A former request or an external unmount may have detached
            // this path without ending the FUSE session.
            if allow_absent {
                return Ok(());
            }
            return Err(format!(
                "{} is not a single visible FUSE mount",
                self.path.display()
            ));
        }
        let errno = match rustix::mount::unmount(
            self.path.as_path(),
            rustix::mount::UnmountFlags::NOFOLLOW,
        ) {
            Ok(()) => return Ok(()),
            Err(errno) => errno,
        };
        let error = std::io::Error::from_raw_os_error(errno.raw_os_error());
        if errno == rustix::io::Errno::PERM {
            // An unprivileged mount may use the setuid FUSE helper. Do not pass -z.
            let output = std::process::Command::new("fusermount3")
                .args(["-u", "--"])
                .arg(&self.path)
                .output()
                .map_err(|e| {
                    format!(
                        "normal FUSE unmount at {}: {error}; fusermount3: {e}",
                        self.path.display()
                    )
                })?;
            if output.status.success() {
                return Ok(());
            }
            return Err(format!(
                "normal FUSE unmount at {}: {}",
                self.path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(format!(
            "normal FUSE unmount at {}: {error}",
            self.path.display()
        ))
    }
}

#[cfg(target_os = "linux")]
/// Refuse mountpoints that would hide files or another mount.
pub fn inspect_mount_directory(path: &Path, require_empty: bool) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("filesystem mountpoint must be absolute".into());
    }
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
    let not_plain = || format!("mount path is not a plain directory: {}", path.display());
    if !metadata.is_dir() {
        return Err(not_plain());
    }
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    if canonical != path {
        return Err(not_plain());
    }
    // The FUSE adapter mounts the canonical path. Check that same spelling
    // so an equivalent path cannot hide an existing mount before capture.
    if FuseExportUnmount::path_is_mountpoint(&canonical)? {
        return Err(format!("mount path is already mounted: {}", path.display()));
    }
    if require_empty && fs::read_dir(path).map_err(|e| e.to_string())?.next().is_some() {
        return Err(format!("filesystem mountpoint must be an empty directory: {}", path.display()));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum AutomaticMountPurpose {
    Create,
    RestoreWritable,
    RestoreReadOnly,
}

#[cfg(target_os = "linux")]
fn prepare_namespace_mount_dir(
    path: &Path,
    require_empty: bool,
    purpose: AutomaticMountPurpose,
) -> Result<bool, String> {
    let created = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if matches!(purpose, AutomaticMountPurpose::RestoreReadOnly) {
                return Err(format!(
                    "automatic mount directory {} is missing; retry import with --read-only --no-mount \
                     instead of --mountpoint, then use filesystem mount with an existing empty host directory",
                    path.display()
                ));
            }
            fs::create_dir(path).map_err(|e| format!("create mount directory {}: {e}", path.display()))?;
            true
        }
        Err(error) => return Err(format!("inspect mount directory {}: {error}", path.display())),
        Ok(_) => false,
    };
    inspect_mount_directory(path, require_empty)?;
    Ok(created)
}

#[cfg(target_os = "linux")]
fn sync_mount_parent(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("sync mount directory parent {}: {error}", path.display()))
}

#[cfg(not(target_os = "linux"))]
struct SecondaryFilesystemMount;

#[cfg(target_os = "linux")]
enum MountSession {
    Running(fuser::BackgroundSession),
    // The FUSE join is a consuming operation. Keep its exact terminal
    // while the same attachment is awaiting admission to storage close.
    Joined(Result<(), String>),
    Quarantined(String),
}

#[cfg(target_os = "linux")]
impl MountSession {
    fn finished(&self) -> bool {
        !matches!(self, Self::Running(session) if !session.guard.is_finished())
    }

    fn request_loop_stopped(&self) -> bool {
        !matches!(self, Self::Running(session) if !session.request_loop_stopped())
    }

    fn carrier_failed(&self) -> bool {
        match self {
            Self::Running(session) => session.carrier_failed(),
            Self::Joined(result) => result.is_err(),
            Self::Quarantined(_) => true,
        }
    }

    fn join(&mut self) -> Result<(), String> {
        if matches!(self, Self::Running(_)) {
            let Self::Running(session) = std::mem::replace(self, Self::Joined(Ok(()))) else { unreachable!() };
            *self = Self::Joined(session.join().map_err(|error| format!("FUSE carrier: {error}")));
        }
        match self {
            Self::Joined(result) => result.clone(),
            Self::Quarantined(error) => Err(error.clone()),
            Self::Running(_) => unreachable!(),
        }
    }
}

#[cfg(target_os = "linux")]
struct SecondaryFilesystemMount {
    owner: SharedPoolDatasetOwner,
    dataset_id: [u8; 16],
    engine: LiveOwnerEngine,
    session: MountSession,
    #[cfg(target_os = "linux")]
    unmount: FuseExportUnmount,
    dataset: String,
    primary: bool,
    read_only: bool,
    dataset_replacement: crate::fuse_vfs_adapter::DatasetReplacementHandle,
}

#[cfg(target_os = "linux")]
impl SecondaryFilesystemMount {
    fn open(
        owner: &SharedPoolDatasetOwner,
        manifest: &LiveOwnerManifest,
        dataset: &str,
        path: &Path,
        requested_read_only: bool,
        root_policy: Option<&ManagedRootPolicy>,
        startup_closes: &mut Vec<(SharedPoolDatasetOwner, bool)>,
    ) -> Result<Self, crate::MountStartupError> {
        use crate::fuse_vfs_adapter::FuseVfsAdapter;
        use crate::mount_options::{MountOptions, TimestampPolicy};
        use tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem;

        let root = root_policy.is_some();
        let selected = if root {
            owner.clone()
        } else {
            owner.attach_filesystem(dataset, requested_read_only).map_err(|e| e.to_string())?
        };
        let mount = (|| -> Result<_, crate::MountStartupError> {
            let (id, read_only, sync) = {
                let mut fs = selected.borrow_mut();
                let read_only = requested_read_only
                    || manifest.read_only
                    || fs.mounted_access_readonly().map_err(|e| e.to_string())?;
                if read_only {
                    fs.observe_read_only_mounted_intents().map_err(|e| e.to_string())?;
                }
                (
                    fs.mounted_dataset_id(),
                    read_only,
                    fs.dataset_catalog()
                        .sync_guarantee(dataset)
                        .map_err(|e| e.to_string())?,
                )
            };
            let id = tidefs_dataset_lifecycle::DatasetId::from_bytes(id);
            let mount_options = root_policy.map_or(
                MountOptions {
                    timestamp_policy: TimestampPolicy::NoAtime,
                    ..MountOptions::default()
                },
                |policy| policy.mount_options,
            );
            let fs_name = root_policy.map_or("tidefs", |policy| policy.fs_name.as_str());
            let timestamp_policy = mount_options.timestamp_policy.for_mount_mode(read_only);
            let writeback = root_policy
                .and_then(|policy| policy.writeback_cache_timeout)
                .filter(|_| !read_only);
            let mut engine = VfsLocalFileSystem::from_shared_filesystem(selected.clone())
                .with_live_mountpoint(path.display().to_string())
                .with_sync_guarantee(sync);
            engine
                .set_timestamp_policy(timestamp_policy.to_engine())
                .map_err(|e| e.to_string())?;
            if read_only {
                engine = engine.with_read_only();
                // A read-only root on a writable import is not fixed.
                if root && manifest.read_only {
                    engine = engine.with_distinct_inode_refill();
                }
            }
            let mut adapter = FuseVfsAdapter::new(Box::new(engine))
                .map_err(|e| format!("filesystem adapter: {e:?}"))?
                .with_local_linux_request_flags()
                .with_registry_close()
                .with_read_cache_budget(&selected)
                .with_dataset_id(id)
                .with_timestamp_policy(timestamp_policy)
                .with_suppress_dir_atime(mount_options.suppress_dir_atime);
            adapter = if let Some(timeout) = writeback {
                let tracker = selected
                    .borrow()
                    .clone_writeback_range_tracker()
                    .map_err(|error| format!("attach mounted writeback tracker: {error}"))?;
                adapter
                    .with_writeback_cache_enabled()
                    .with_writeback_cache_timeout(timeout)
                    .with_writeback_range_tracker(tracker)
            } else {
                adapter.with_writeback_cache_disabled()
            };
            if mount_options.sync {
                adapter = adapter.with_force_sync_writes();
            }
            if let Some(policy) = root_policy {
                adapter = adapter.with_coherency_profile(policy.profile);
                if let Some(demand) = &policy.request_demand {
                    adapter = adapter.with_shared_root_request_demand(Arc::clone(demand));
                }
            } else {
                // A child uses the daemon's inode generation for EOF. Even
                // a read-only attachment does not imply a fixed Pool import.
                adapter = adapter.with_local_read_cache_retention(false);
            }
            if read_only {
                adapter = adapter.with_read_only();
            }
            // Reapply the original import decision after marking the new
            // carrier read-only. Its requested mode alone is not authority.
            if root_policy.is_some_and(|policy| policy.fixed_read_cache) {
                adapter = adapter.with_local_read_cache_retention(true);
            }
            let mut options = vec![
                if read_only {
                    fuser::MountOption::RO
                } else {
                    fuser::MountOption::RW
                },
                fuser::MountOption::FSName(fs_name.into()),
                fuser::MountOption::DefaultPermissions,
            ];
            options.extend(crate::fuse_mount_options_for_mode(
                &mount_options,
                read_only,
            ));
            if writeback.is_some() {
                options.push(fuser::MountOption::WritebackCache);
            }
            let engine = adapter.engine_handle();
            let dataset_replacement = adapter.dataset_replacement_handle();
            let session = fuser::spawn_mount2(adapter, path, &options)
                .map_err(|e| format!("FUSE mount {}: {e}", path.display()))?;
            let ready = session.wait_until_initialized(Duration::from_secs(
                crate::MOUNT_FUSE_INIT_TIMEOUT_SECS,
            ));
            let unmount = if !matches!(ready, Ok(true)) || session.guard.is_finished() {
                Err(format!(
                    "FUSE did not initialize at {}: {ready:?}",
                    path.display()
                ))
            } else {
                FuseExportUnmount::capture(path)
            };
            match unmount {
                Ok(unmount) => {
                    dataset_replacement.install_kernel_cache_invalidator(session.notifier());
                    Ok((session, unmount, engine, *id.as_bytes(), read_only, dataset_replacement))
                }
                Err(reason) => {
                    let joined = session.join().map_err(|error| format!("FUSE carrier: {error}"));
                    let root_close = if root {
                        match selected.retire_joined_filesystem(&selected, read_only, FUSE_ADMIN_DRAIN_WAIT) {
                            Ok(()) => { dataset_replacement.release_joined_read_caches(); Ok(()) }
                            Err(tidefs_local_filesystem::FileSystemError::DirtyAdmissionDeferred) => {
                                startup_closes.push((selected.clone(), read_only));
                                Ok(())
                            }
                            Err(error) => Err(format!("close joined root filesystem: {error}")),
                        }
                    } else {
                        Ok(())
                    };
                    Err(crate::MountStartupError {
                        reason,
                        #[cfg(target_os = "linux")]
                        drained_owner: None, // Joined engine, not a drained Pool.
                        close_error: combine_completion_results(joined, root_close).err(),
                    })
                }
            }
        })();
        match mount {
            Ok((session, unmount, engine, dataset_id, read_only, dataset_replacement)) => {
                Ok(Self {
                    owner: selected,
                    dataset_id,
                    engine,
                    session: MountSession::Running(session),
                    unmount,
                    dataset: dataset.to_string(),
                    primary: root,
                    read_only,
                    dataset_replacement,
                })
            }
            Err(error) if root => Err(error),
            Err(error) => {
                let close = match owner.retire_joined_filesystem(&selected, requested_read_only, FUSE_ADMIN_DRAIN_WAIT) {
                    Err(tidefs_local_filesystem::FileSystemError::DirtyAdmissionDeferred) => {
                        // No mount was registered, but the initialized
                        // engine still has an exact retirement owner.
                        startup_closes.push((selected, requested_read_only));
                        Ok(())
                    }
                    result => result.map_err(|error| format!("close filesystem: {error}")),
                };
                Err(crate::MountStartupError {
                    reason: error.reason,
                    #[cfg(target_os = "linux")]
                    drained_owner: error.drained_owner,
                    close_error: combine_completion_results(
                        error.close_error.map_or(Ok(()), Err), close,
                    ).err(),
                })
            }
        }
    }

    fn prepare_close(&self, wait_until: Option<Instant>) -> Result<(), String> {
        if !matches!(self.session, MountSession::Running(_)) { return Ok(()); }
        self.unmount.unmount(true)?;
        if let Some(wait_until) = wait_until {
            // A normal unmount removes the path, not necessarily the last
            // kernel reference. Do not take the session from the registry
            // until its thread can be joined without waiting for an alias.
            while !self.session.finished() {
                let left = wait_until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(format!(
                        "FUSE path {} was detached but its carrier is still draining; release any remaining mounts or references and retry",
                        self.unmount.path.display()
                    ));
                }
                thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
        Ok(())
    }

    fn retire_activity(&self, retired: &mut RetiredCacheActivity) {
        // Fold once, after the last callback and before releasing the registry.
        retired.reads = retired
            .reads
            .zip(self.dataset_replacement.read_cache_activity().ok())
            .map(|(previous, last)| previous.plus(last));
        retired.attrs = retired
            .attrs
            .zip(self.dataset_replacement.getattr_cache_activity().ok())
            .map(|(previous, last)| previous.plus(last));
    }


}

#[cfg(target_os = "linux")]
struct RetiredCacheActivity {
    reads: Option<ReadCacheStats>,
    attrs: Option<GetattrActivity>,
}

#[derive(Clone, Copy, Serialize)]
struct CacheSampling {
    sampled_mounts: usize,
    unavailable_mounts: usize,
    busy_mounts: usize,
    retired_activity_complete: bool,
}

impl CacheSampling {
    fn complete_empty() -> Self {
        Self {
            sampled_mounts: 0,
            unavailable_mounts: 0,
            busy_mounts: 0,
            retired_activity_complete: true,
        }
    }

    fn record<T>(&mut self, sample: &Result<T, CacheSampleError>) {
        match sample {
            Ok(_) => self.sampled_mounts += 1,
            Err(error) => {
                self.unavailable_mounts += 1;
                self.busy_mounts += usize::from(*error == CacheSampleError::Busy);
            }
        }
    }
}

impl std::fmt::Display for CacheSampling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "sampled_mounts={} unavailable_mounts={} busy_mounts={} retired_activity_complete={}",
            self.sampled_mounts,
            self.unavailable_mounts,
            self.busy_mounts,
            self.retired_activity_complete
        )
    }
}

#[cfg(target_os = "linux")]
#[derive(Default, Serialize)]
struct KernelDirectoryCacheReport {
    host_fuse_mounts: usize,
    listing_retention_mounts: usize,
    plus_child_retention_mounts: usize,
}

#[derive(Serialize)]
struct ActivitySample<T> {
    activity: Option<T>,
    sampling: CacheSampling,
}

impl<T> ActivitySample<T> {
    fn new(retired: Option<T>) -> Self {
        let mut sampling = CacheSampling::complete_empty();
        sampling.retired_activity_complete = retired.is_some();
        Self { activity: retired, sampling }
    }

    fn include(&mut self, mount: Result<T, CacheSampleError>, plus: impl FnOnce(T, T) -> T) {
        self.sampling.record(&mount);
        self.activity = self
            .activity
            .take()
            .zip(mount.ok())
            .map(|(total, live)| plus(total, live));
    }
}

struct MountedCacheActivity {
    reads: ActivitySample<ReadCacheStats>,
    retired_reads: Option<ReadCacheStats>,
    attrs: ActivitySample<GetattrActivity>,
}

impl MountedCacheActivity {
    fn new(retired_reads: Option<ReadCacheStats>, retired_attrs: Option<GetattrActivity>) -> Self {
        Self {
            reads: ActivitySample::new(retired_reads),
            retired_reads,
            attrs: ActivitySample::new(retired_attrs),
        }
    }

    fn reads_json(&self, import_id: Option<&str>) -> serde_json::Value {
        json!({
            "import_id": import_id,
            "sampling": self.reads.sampling,
            "activity": self.reads.activity,
            "retired_activity": self.retired_reads,
        })
    }

    fn sample(&mut self, mount: &crate::fuse_vfs_adapter::DatasetReplacementHandle) {
        self.reads.include(mount.read_cache_activity(), ReadCacheStats::plus);
        self.attrs.include(mount.getattr_cache_activity(), GetattrActivity::plus);
    }
}

// A busy live cache must not turn a Pool aggregate into a partial sum.
struct MountedCacheReport {
    reads: Option<ReadCacheReport>,
    retired_reads: Option<ReadCacheStats>,
    read_sampling: CacheSampling,
    #[cfg(target_os = "linux")]
    kernel_directory_cache: KernelDirectoryCacheReport,
    attrs: Option<GetattrSample>,
    retired_attrs: Option<GetattrActivity>,
    attr_sampling: CacheSampling,
}

impl MountedCacheReport {
    fn empty() -> Self {
        Self {
            reads: Some(ReadCacheReport::default()),
            retired_reads: Some(ReadCacheStats::default()),
            read_sampling: CacheSampling::complete_empty(),
            #[cfg(target_os = "linux")]
            kernel_directory_cache: KernelDirectoryCacheReport::default(),
            attrs: Some(GetattrSample::default()),
            retired_attrs: Some(GetattrActivity::default()),
            attr_sampling: CacheSampling::complete_empty(),
        }
    }

    #[cfg(target_os = "linux")]
    fn include_retired_reads(&mut self, retired: Option<ReadCacheStats>) {
        self.read_sampling.retired_activity_complete = retired.is_some();
        self.retired_reads = retired;
    }

    fn pool_read_activity(&self) -> Option<ReadCacheStats> {
        Some(self.reads.as_ref()?.pool.activity.plus(self.retired_reads?))
    }

    fn include_read(&mut self, mount: Result<ReadCacheSample, CacheSampleError>) {
        self.read_sampling.record(&mount);
        if let Ok(sample) = mount {
            if let Some(report) = &mut self.reads {
                report.include(sample);
            }
        } else {
            self.reads = None;
        }
    }

    fn sample_read(&mut self, mount: &crate::fuse_vfs_adapter::DatasetReplacementHandle) {
        if self.reads.is_some() {
            self.include_read(mount.read_cache_stats());
        } else {
            // The aggregate is already unavailable. Count the lock result
            // without walking the residency and history we would discard.
            self.read_sampling.record(&mount.probe_read_cache_sample());
        }
    }

    #[cfg(target_os = "linux")]
    fn include_retired_attrs(&mut self, retired: Option<GetattrActivity>) {
        self.attr_sampling.retired_activity_complete = retired.is_some();
        self.retired_attrs = retired;
    }

    fn pool_getattr_sample(&self) -> Option<GetattrSample> {
        let mut sample = self.attrs?;
        sample.activity = sample.activity.plus(self.retired_attrs?);
        Some(sample)
    }

    fn include_attr(&mut self, mount: Result<GetattrSample, CacheSampleError>) {
        self.attr_sampling.record(&mount);
        self.attrs = self
            .attrs
            .zip(mount.ok())
            .map(|(total, live)| total.plus(live));
    }

    fn include(&mut self, mount: &crate::fuse_vfs_adapter::DatasetReplacementHandle) {
        #[cfg(target_os = "linux")]
        if let Some(policy) = mount.kernel_directory_cache_policy() {
            self.kernel_directory_cache.host_fuse_mounts += 1;
            self.kernel_directory_cache.listing_retention_mounts += usize::from(policy.listing_retention);
            self.kernel_directory_cache.plus_child_retention_mounts += usize::from(policy.plus_child_retention);
        }
        // Sample remaining caches even after a refusal to report coverage.
        self.sample_read(mount);
        self.include_attr(mount.getattr_cache_stats());
    }
}

#[cfg(target_os = "linux")]
struct SecondaryFilesystemMounts {
    primary: SharedPoolDatasetOwner,
    primary_mount: Option<FuseExportUnmount>,
    root_policy: Option<ManagedRootPolicy>,
    exit_on_unmount: bool,
    mounts: Vec<SecondaryFilesystemMount>,
    startup_closes: Vec<(SharedPoolDatasetOwner, bool)>,
    retired: RetiredCacheActivity,
    pressure: std::sync::Weak<Mutex<Self>>,
    next_donor: usize,
    // Admission refusal leaves a Joined row for retry. A failed join or
    // terminal close remains an export error even after closing siblings.
    first_close_error: Option<String>,
}

#[cfg(target_os = "linux")]
impl crate::read_cache::PoolVictims for SecondaryFilesystemMounts {
    fn try_fund(&mut self, request: crate::read_cache::FundingRequest) -> bool {
        // Allow four donor probes, plus one registry row for the requester.
        // Scan at most one rotation even when fewer mounts are present.
        let mut probes = 0;
        let requester = request.recipient.as_bytes();
        for _ in 0..self.mounts.len().min(5) {
            let index = self.next_donor % self.mounts.len();
            self.next_donor = index + 1;
            let mount = &self.mounts[index];
            if &mount.dataset_id == requester {
                continue;
            }
            if mount.dataset_replacement.try_donate(request) {
                return true;
            }
            probes += 1;
            if probes == 4 {
                break;
            }
        }
        false
    }
}

#[cfg(target_os = "linux")]
impl SecondaryFilesystemMounts {
    fn cache_activity_report(&self, primary: &crate::fuse_vfs_adapter::DatasetReplacementHandle) -> MountedCacheActivity {
        let mut report = MountedCacheActivity::new(self.retired.reads, self.retired.attrs);
        if self.primary_mount.is_some() {
            report.sample(primary);
        }
        for mount in &self.mounts {
            report.sample(&mount.dataset_replacement);
        }
        report
    }

    fn read_cache_report(&self, admin: &LiveOwnerAdmin) -> Option<MountedCacheReport> {
        let mut report = if self.primary_mount.is_some() {
            admin.primary_read_cache_report()?
        } else {
            MountedCacheReport::empty()
        };
        report.include_retired_reads(self.retired.reads);
        for mount in &self.mounts {
            report.sample_read(&mount.dataset_replacement);
        }
        Some(report)
    }

    fn cache_report(&self, admin: &LiveOwnerAdmin) -> Option<MountedCacheReport> {
        // The managed root is already in mounts (or currently unmounted).
        // Only a separate primary carrier needs the original adapter.
        let mut report = if self.primary_mount.is_some() {
            admin.primary_cache_report()?
        } else {
            MountedCacheReport::empty()
        };
        report.include_retired_reads(self.retired.reads);
        report.include_retired_attrs(self.retired.attrs);
        for mount in &self.mounts {
            report.include(&mount.dataset_replacement);
        }
        Some(report)
    }

    fn attach(&mut self, mount: SecondaryFilesystemMount) {
        mount.dataset_replacement.set_pressure(self.pressure.clone());
        self.mounts.push(mount);
    }

    fn visible_secondary_mounts<'a>(&'a self, rows: &'a [MountInfoRow<'a>]) -> impl Iterator<Item = &'a SecondaryFilesystemMount> {
        self.mounts.iter().filter(move |mount| {
            !mount.session.request_loop_stopped() && mount.unmount.is_visible_in_inventory(rows)
        })
    }

    fn visible_dataset_paths(&self) -> (Option<String>, BTreeMap<[u8; 16], String>) {
        let mut paths = BTreeMap::new();
        if self.mounts.is_empty() && self.primary_mount.is_none() {
            return (None, paths);
        }
        let Ok(table) = fs::read("/proc/self/mountinfo") else { return (None, paths); };
        let rows: Vec<_> = mountinfo_rows(&table).collect();
        for mount in self.visible_secondary_mounts(&rows) {
            paths.insert(mount.dataset_id, mount.unmount.path.display().to_string());
        }
        let primary = self.primary_mount.as_ref()
            .filter(|mount| mount.is_visible_in_inventory(&rows))
            .map(|mount| mount.path.display().to_string());
        (primary, paths)
    }

    fn check_export_mounts(&self) -> Result<Option<&Path>, String> {
        if self.primary_mount.is_none() && self.mounts.is_empty() {
            return Ok(None);
        }
        let table = fs::read("/proc/self/mountinfo").map_err(|e| format!("read mountinfo: {e}"))?;
        let rows: Vec<_> = mountinfo_rows(&table).collect();
        let mut present = std::collections::BTreeSet::new();
        let mut primary_path = None;
        if let Some(primary) = &self.primary_mount {
            // Unlike managed mounts, the direct primary must be present for
            // admin export. Its session drives shutdown after external detach.
            if !primary.check_visible_mount(&rows)? {
                return Err(format!("{} is not a single visible FUSE mount", primary.path.display()));
            }
            present.insert(primary.identity.id);
            primary_path = Some(primary.path.as_path());
        }
        for mount in &self.mounts {
            if mount.unmount.check_visible_mount(&rows)? {
                present.insert(mount.unmount.identity.id);
                if mount.primary {
                    primary_path = Some(mount.unmount.path.as_path());
                }
            }
        }
        // Check the whole graph before detaching any carrier. A foreign
        // subtree starts at an unmanaged child of an owned mount.
        if let Some(row) = rows.iter()
            .find(|row| present.contains(&row.parent) && !present.contains(&row.id))
        {
            return Err(format!(
                "unmanaged mount at {}; unmount it before exporting the Pool",
                String::from_utf8_lossy(row.path)
            ));
        }
        Ok(primary_path)
    }

    fn sole_writable_root_is_serving(&self) -> bool {
        let [root] = self.mounts.as_slice() else { return false };
        self.first_close_error.is_none()
            && root.primary
            && !root.read_only
            && !root.session.finished()
            && root.unmount.is_visible_for_report()
    }

    fn automatic_mountpoint(
        &self,
        dataset: &str,
        purpose: AutomaticMountPurpose,
    ) -> Result<Option<PathBuf>, String> {
        let (parent, leaf) = dataset.rsplit_once('/').unwrap_or(("root", dataset));
        let normal = |component: &str| !matches!(component, "" | "." | "..") && !component.contains('\0');
        if !dataset.split('/').all(normal) || dataset == "root" {
            return Err(format!("invalid filesystem mount path '{dataset}'"));
        }
        let parent_mount = if let Some(mount) = self.mounts.iter().find(|mount| mount.dataset == parent) {
            if mount.session.finished() {
                return Err(format!("parent filesystem '{parent}' is no longer mounted"));
            }
            &mount.unmount
        } else if self.primary.borrow().mounted_dataset_path() == parent {
            let Some(mount) = self.primary_mount.as_ref() else { return Ok(None); };
            mount
        } else {
            return Ok(None);
        };
        // A hidden mount still has its original ID, but pathname operations
        // below it would reach the covering filesystem instead.
        if !parent_mount.is_visible_for_report() {
            return Err(format!("parent filesystem '{parent}' is no longer mounted"));
        }
        let mut directory = parent_mount.path.clone();
        let synthetic_root = parent == "root" && dataset.contains('/');
        let created_ancestor = if synthetic_root {
            // Explicit root/child and direct child are distinct catalog paths.
            directory.push("root");
            prepare_namespace_mount_dir(&directory, false, purpose)?
        } else {
            false
        };
        let path = directory.join(leaf);
        let created_leaf = prepare_namespace_mount_dir(&path, true, purpose)?;
        let live_create = matches!(purpose, AutomaticMountPurpose::Create);
        // A catalog entry must not outlive the path needed for read-only
        // reimport. Writable import also persists each edge it repairs.
        if live_create || created_leaf {
            sync_mount_parent(&directory)?;
        }
        if (live_create && synthetic_root) || created_ancestor {
            sync_mount_parent(&parent_mount.path)?;
        }
        Ok(Some(path))
    }

    fn restore_on_pool_mount(&mut self, manifest: &LiveOwnerManifest) -> Result<(), String> {
        if manifest.rebuild_only || (self.primary_mount.is_none() && !self.mounts.iter().any(|mount| mount.primary)) {
            return Ok(());
        }
        let paths: Vec<_> = {
            let owner = self.primary.borrow();
            // An explicit named mount selects only that dataset. The pool
            // root mount owns the ordinary group of automatic filesystems.
            if owner.mounted_dataset_id() != [0; 16] {
                return Ok(());
            }
            owner
                .dataset_catalog()
                .list_all()
                .into_iter()
                .filter_map(|(path, _, kind, _, flags, state)| {
                    (kind == DatasetType::Filesystem
                        && state.to_u8() == 0
                        && flags.contains(tidefs_dataset_lifecycle::DatasetFlags::AUTO_MOUNT))
                    .then_some(path)
                })
                .collect()
        };
        let purpose = if manifest.read_only {
            AutomaticMountPurpose::RestoreReadOnly
        } else {
            AutomaticMountPurpose::RestoreWritable
        };
        for path in paths {
            let mount = self
                .automatic_mountpoint(&path, purpose)
                .and_then(|mountpoint| {
                    let Some(mountpoint) = mountpoint else {
                        return Ok(None);
                    };
                    self.open_carrier(manifest, &path, &mountpoint, manifest.read_only, false)
                        .map(Some)
                });
            match mount {
                Ok(None) => {
                    eprintln!("filesystem '{}/{path}' not mounted: its parent is not mounted", manifest.pool_name);
                }

                Ok(Some(mount)) => self.attach(mount),
                Err(error) => {
                    return Err(format!(
                        "mount {}/{path}: {error}",
                        manifest.pool_name
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_startup_carriers(&self) -> Result<(), String> {
        if let Some(mount) = self
            .mounts
            .iter()
            .find(|mount| mount.session.request_loop_stopped())
        {
            return Err(format!(
                "FUSE carrier for filesystem '{}' stopped before live owner publication",
                mount.dataset,
            ));
        }
        Ok(())
    }

    fn open_carrier(
        &mut self,
        manifest: &LiveOwnerManifest,
        dataset: &str,
        path: &Path,
        read_only: bool,
        managed_root: bool,
    ) -> Result<SecondaryFilesystemMount, String> {
        let root_policy = if managed_root {
            self.root_policy.as_ref()
        } else {
            None
        };
        Self::retry_startup_closes(&self.primary, &mut self.startup_closes)?;
        SecondaryFilesystemMount::open(&self.primary, manifest, dataset, path, read_only, root_policy,
            &mut self.startup_closes)
            .map_err(|error| match error.close_error {
                Some(close) => {
                    let close = format!("close filesystem '{dataset}' after failed startup: {close}");
                    self.first_close_error.get_or_insert_with(|| close.clone());
                    format!("{}; additionally {close}", error.reason)
                }
                None => error.reason,
            })
    }

    fn retry_startup_closes(primary: &SharedPoolDatasetOwner, pending: &mut Vec<(SharedPoolDatasetOwner, bool)>) -> Result<(), String> {
        let mut failure = None;
        for index in (0..pending.len()).rev() {
            let (owner, read_only) = &pending[index];
            match primary.retire_joined_filesystem(owner, *read_only, FUSE_ADMIN_DRAIN_WAIT) {
                Ok(()) => { pending.swap_remove(index); }
                Err(error) => { failure.get_or_insert_with(|| format!("retire failed-start filesystem: {error}")); }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// A finite wait is for admin requests only. Once the owner has committed
    /// to teardown it must drain before returning storage custody.
    fn unmount_all(&mut self, wait_until: Option<Instant>) -> Result<(), String> {
        let mut failure = None;
        for index in (0..self.mounts.len()).rev() {
            let mount = &self.mounts[index];
            if let Err(error) = mount.prepare_close(wait_until) {
                failure.get_or_insert(error);
                continue;
            }
            let dataset = mount.dataset.clone();
            if let Err(error) = self.close_mount(index, &dataset) { failure.get_or_insert(error); }
        }
        combine_completion_results(failure.map_or(Ok(()), Err),
            Self::retry_startup_closes(&self.primary, &mut self.startup_closes))
    }

    fn unmount_one(
        &mut self,
        dataset: &str,
        id: [u8; 16],
        stop_owner: impl FnOnce(),
    ) -> Result<(), String> {
        let index = self.mounts.iter().position(|mount| mount.dataset_id == id)
            .ok_or_else(|| format!("filesystem '{dataset}' has no independently mounted carrier"))?;
        let mount = &self.mounts[index];
        mount.prepare_close(Some(Instant::now() + FUSE_ADMIN_DRAIN_WAIT))?;
        let root = mount.primary;
        self.close_mount(index, dataset).inspect_err(|_| {
            if root && self.first_close_error.is_some() {
                // A refused storage turn alone is not a terminal failure.
                stop_owner();
            }
        })
    }

    fn finish_detached_carrier(
        &mut self,
        dataset: &str,
        root: bool,
        shutdown: &AtomicBool,
    ) -> Result<(), String> {
        self.close_result()?;
        let index = if root {
            self.mounts.iter().position(|mount| mount.primary)
        } else {
            let id = self.primary.borrow().dataset_catalog().mount_lookup(dataset).ok();
            id.and_then(|id| self.mounts.iter().position(|mount| mount.dataset_id == *id.as_bytes()))
        };
        let Some(index) = index else { return Ok(()); };
        let carrier = &self.mounts[index];
        // Unlike explicit unmount, remount never detaches a visible path.
        if !carrier.session.finished()
            || FuseExportUnmount::path_is_mountpoint(&carrier.unmount.path)?
        {
            return Err(if root {
                "root mount already exists".into()
            } else {
                format!("filesystem '{dataset}' already mounted")
            });
        }
        if root && self.exit_on_unmount {
            return Err("pool owner is shutting down after root unmount".into());
        }
        self.close_mount(index, dataset).inspect_err(|_| {
            if root && self.first_close_error.is_some() {
                shutdown.store(true, Ordering::Release);
            }
        })
    }

    fn close_mount(&mut self, index: usize, dataset: &str) -> Result<(), String> {
        let mount = &mut self.mounts[index];
        if let MountSession::Quarantined(error) = &mount.session { return Err(error.clone()); }
        let joined = mount.session.join();
        let storage = self.primary.retire_joined_filesystem(&mount.owner, mount.read_only, FUSE_ADMIN_DRAIN_WAIT);
        let retry = matches!(storage, Err(tidefs_local_filesystem::FileSystemError::DirtyAdmissionDeferred));
        let retired = storage.is_ok();
        if retired {
            mount.retire_activity(&mut self.retired);
            mount.dataset_replacement.release_joined_read_caches();
        }
        let carrier_failed = joined.is_err();
        let result = combine_completion_results(joined, storage.map_err(|error| error.to_string()))
            .map_err(|error| format!("close filesystem '{dataset}': {error}"));
        if let Err(error) = &result {
            if carrier_failed || !retry { self.first_close_error.get_or_insert_with(|| error.clone()); }
            if !retired && !retry { mount.session = MountSession::Quarantined(error.clone()); }
        }
        if retired { self.mounts.remove(index); }
        result
    }

    fn close_result(&self) -> Result<(), String> {
        self.first_close_error.clone().map_or(Ok(()), Err)
    }
}

pub fn start_fuse_owner(
    config: LiveOwnerConfig,
    engine: LiveOwnerEngine,
    dataset_replacement: crate::fuse_vfs_adapter::DatasetReplacementHandle,
    pool_owner: SharedPoolDatasetOwner,
    shutdown: Arc<AtomicBool>,
) -> Result<LiveOwnerHandle, String> {
    start_fuse_owner_with_export(
        config,
        engine,
        dataset_replacement,
        pool_owner,
        shutdown,
        PoolExportCompletion::new(),
        #[cfg(feature = "block-volume")]
        false,
    )
}

pub(crate) struct ManagedRootPolicy {
    pub(crate) profile: CoherencyProfile,
    pub(crate) fixed_read_cache: bool,
    /// Root receivers are serial across replacements: join the old
    /// carrier before another receiver can set or clear this signal.
    #[cfg(target_os = "linux")]
    pub(crate) request_demand: Option<Arc<AtomicBool>>,
    /// Timeout for an explicitly requested kernel writeback cache.
    pub(crate) writeback_cache_timeout: Option<u64>,
    pub(crate) fs_name: String,
    /// Keep the effective root request across carrier replacement.
    pub(crate) mount_options: crate::mount_options::MountOptions,
}

pub(crate) enum RootCarrierStartup<'a> {
    Legacy,
    Managed {
        session: Option<fuser::BackgroundSession>,
        path: &'a Path,
        exit_on_unmount: bool,
        policy: ManagedRootPolicy,
    },
}

pub(crate) fn start_local_fuse_owner(
    config: LiveOwnerConfig,
    engine: LiveOwnerEngine,
    dataset_replacement: crate::fuse_vfs_adapter::DatasetReplacementHandle,
    pool_owner: SharedPoolDatasetOwner,
    shutdown: Arc<AtomicBool>,
    startup: RootCarrierStartup<'_>,
) -> Result<LiveOwnerHandle, crate::MountStartupError> {
    let managed_mount = cfg!(target_os = "linux")
        && matches!(
            &startup,
            RootCarrierStartup::Managed {
                session: Some(_),
                ..
            }
        );
    let (root_policy, mountpoint, exit_on_unmount, initial) = match startup {
        RootCarrierStartup::Legacy => (None, Some(config.mountpoint.as_path()), false, None),
        RootCarrierStartup::Managed {
            session,
            path,
            exit_on_unmount,
            policy,
        } => {
            #[cfg(target_os = "linux")]
            let initial = if let Some(session) = session {
                let unmount = match FuseExportUnmount::capture(path) {
                    Ok(unmount) => unmount,
                    Err(error) => {
                        let drain = session
                            .join()
                            .map_err(|error| format!("FUSE carrier: {error}"));
                        return Err(crate::MountStartupError::after_managed_mount(
                            error,
                            drain,
                            &pool_owner,
                        ));
                    }
                };
                Some(SecondaryFilesystemMount {
                    owner: pool_owner.clone(),
                    dataset_id: [0; 16],
                    engine: engine.clone(),
                    session: MountSession::Running(session),
                    unmount,
                    dataset: "root".into(),
                    primary: true,
                    read_only: config.read_only,
                    dataset_replacement: dataset_replacement.clone(),
                })
            } else {
                None
            };
            #[cfg(not(target_os = "linux"))]
            let initial = {
                let _ = (session, path);
                None
            };
            (Some(policy), None, exit_on_unmount, initial)
        }
    };
    let completion = PoolExportCompletion::for_fuse_mount(
        mountpoint,
        &pool_owner,
        root_policy,
        exit_on_unmount,
        initial,
    )?;
    start_fuse_owner_with_export(
        config,
        engine,
        dataset_replacement,
        pool_owner.clone(),
        shutdown,
        completion.clone(),
        #[cfg(feature = "block-volume")]
        true,
    )
    .map_err(|reason| {
        let drain = completion.drain_registered_filesystems();
        if managed_mount {
            crate::MountStartupError::after_managed_mount(reason, drain, &pool_owner)
        } else {
            crate::MountStartupError {
                reason,
                #[cfg(target_os = "linux")]
                drained_owner: None,
                close_error: drain.err(),
            }
        }
    })
}

fn start_fuse_owner_with_export(
    config: LiveOwnerConfig,
    engine: LiveOwnerEngine,
    dataset_replacement: crate::fuse_vfs_adapter::DatasetReplacementHandle,
    pool_owner: SharedPoolDatasetOwner,
    shutdown: Arc<AtomicBool>,
    export_completion: PoolExportCompletion,
    #[cfg(feature = "block-volume")] local_shutdown_needs_safe_stop: bool,
) -> Result<LiveOwnerHandle, String> {
    start_owner(
        config,
        "fuse",
        LiveOwnerAdmin::Fuse {
            engine,
            dataset_replacement,
            cache_host_admission: pool_owner.read_cache_budget().0.mounted_read_cache_host_admission(),
            pool_owner,
            #[cfg(feature = "block-volume")]
            local_shutdown_needs_safe_stop,
        },
        None,
        shutdown,
        export_completion,
    )
}

/// Start the existing live-owner protocol for a standalone ublk Pool owner.
///
/// The supplied runtime is the same neutral owner used by the block backend;
/// `active_volume` seeds export admission for the lifetime of the carrier.
#[cfg(feature = "block-volume")]
pub fn start_block_owner(
    config: LiveOwnerConfig,
    runtime: SharedPoolRuntime,
    active_volume: String,
    shutdown: Arc<AtomicBool>,
    stop: std::sync::mpsc::Sender<StandaloneExportRequest>,
    close_waker: Option<QueueWaker>,
    #[cfg(target_os = "linux")]
    named_packs: Option<tidefs_block_volume_adapter_daemon::storage_backend::NamedPackControl>,
) -> Result<LiveOwnerHandle, String> {
    let mut completion = PoolExportCompletion::new();
    let state = Arc::get_mut(&mut completion.state).expect("new export completion is private");
    state.standalone_stop = Some(Mutex::new(StandaloneExport { requests: stop, waker: close_waker }));
    #[cfg(target_os = "linux")]
    { state.standalone_named_packs = named_packs; }
    start_owner(
        config,
        "ublk",
        LiveOwnerAdmin::StandaloneBlock { runtime },
        Some(active_volume),
        shutdown,
        completion,
    )
}

#[cfg(target_os = "linux")]
fn label_owner_process(pool: &str) {
    // comm is a display label, not a way to find or authorize an owner.
    // Linux limits it to 15 visible bytes; use only simple ASCII there.
    let mut name = String::from("tidefsd ");
    name.extend(pool.chars().take(7).map(|c| {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            c
        } else {
            '?'
        }
    }));
    // A restricted procfs must not cause a successfully prepared mount to fail.
    let _ = fs::write("/proc/self/comm", name);
}

fn start_owner(
    config: LiveOwnerConfig,
    owner_kind: &str,
    admin: LiveOwnerAdmin,
    #[cfg(feature = "block-volume")] active_volume: Option<String>,
    #[cfg(not(feature = "block-volume"))] _active_volume: Option<String>,
    shutdown: Arc<AtomicBool>,
    export_completion: PoolExportCompletion,
) -> Result<LiveOwnerHandle, String> {
    fs::create_dir_all(&config.runtime_dir).map_err(|err| {
        format!(
            "create live owner runtime dir {}: {err}",
            config.runtime_dir.display()
        )
    })?;

    let socket_path = config.runtime_dir.join("owner.sock");
    let manifest_path = config.runtime_dir.join("owner.json");
    prepare_socket_path(&socket_path)?;

    let listener = UnixListener::bind(&socket_path)
        .map_err(|err| format!("bind live owner socket {}: {err}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|err| format!("set nonblocking live owner socket: {err}"))?;
    let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o660));

    let cache_import_id = if matches!(&admin, LiveOwnerAdmin::Fuse { .. }) {
        let mut bytes = [0; 16];
        fs::File::open("/dev/urandom")
            .and_then(|mut source| source.read_exact(&mut bytes))
            .ok()
            .map(|()| hex_uuid(&bytes))
    } else {
        None
    };
    let manifest = LiveOwnerManifest {
        cache_import_id,
        protocol: "tidefs-live-owner-admin-v1".to_string(),
        owner_kind: owner_kind.to_string(),
        pool_name: config.pool_name.clone(),
        pool_uuid: hex_uuid(&config.pool_uuid),
        pid: std::process::id(),
        backing_dir: fs::canonicalize(&config.backing_dir)
            .unwrap_or_else(|_| config.backing_dir.clone())
            .display()
            .to_string(),
        mountpoint: config.mountpoint.display().to_string(),
        socket_path: socket_path.display().to_string(),
        read_only: config.read_only,
        rebuild_only: config.rebuild_only,
    };
    #[cfg(target_os = "linux")]
    if let Some(mounts) = &export_completion.state.secondary {
        let mut mounts = mounts
            .lock()
            .map_err(|_| "secondary filesystem mount lock poisoned")?;
        if let Err(error) = mounts.restore_on_pool_mount(&manifest) {
            cleanup_endpoint(&socket_path, &manifest_path);
            return Err(error);
        }
    }
    #[cfg(target_os = "linux")]
    label_owner_process(&manifest.pool_name);
    if let Err(error) = write_manifest(&manifest_path, &manifest, || {
        // The manifest write can take time after child restore. Recheck at
        // the rename boundary and leave the registered sessions to unwind.
        #[cfg(target_os = "linux")]
        if let Some(mounts) = &export_completion.state.secondary {
            return mounts
                .lock()
                .map_err(|_| "secondary filesystem mount lock poisoned".to_owned())?
                .check_startup_carriers();
        }
        Ok(())
    }) {
        cleanup_endpoint(&socket_path, &manifest_path);
        return Err(error);
    }

    let thread_manifest = manifest.clone();
    let thread_shutdown = Arc::clone(&shutdown);
    let thread_export_completion = export_completion.clone();
    #[cfg(feature = "block-volume")]
    let block_export = Arc::new(BlockExportState::new(active_volume.map(|volume| {
        ActiveBlockExport {
            volume,
            shutdown: Arc::clone(&shutdown),
        }
    })));
    #[cfg(feature = "block-volume")]
    let thread_block_export = Arc::clone(&block_export);
    let join = thread::spawn(move || {
        let mut clients = Vec::<JoinHandle<()>>::new();
        while !thread_shutdown.load(Ordering::Acquire) {
            reap_finished_clients(&mut clients);
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let manifest = thread_manifest.clone();
                    let admin = admin.clone();
                    let shutdown = Arc::clone(&thread_shutdown);
                    let export_completion = thread_export_completion.clone();
                    #[cfg(feature = "block-volume")]
                    let block_export = Arc::clone(&thread_block_export);
                    let client = thread::spawn(move || {
                        handle_client(
                            stream,
                            &manifest,
                            &admin,
                            #[cfg(feature = "block-volume")]
                            &block_export,
                            &export_completion,
                            &shutdown,
                        );
                    });
                    clients.push(client);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    // A connection can wake the listener immediately. Keep the
                    // idle tick for shutdown sources that cannot wake this fd.
                    let mut fds = [PollFd::new(&listener, PollFlags::IN)];
                    let tick = Timespec { tv_sec: 0, tv_nsec: 50_000_000 };
                    match poll(&mut fds, Some(&tick)) {
                        Ok(0) | Err(rustix::io::Errno::INTR) => (),
                        Ok(_) if fds[0].revents().contains(PollFlags::IN) => (),
                        result => {
                            eprintln!("tidefs live owner: listener wait failed: {result:?}, events {:?}", fds[0].revents());
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
                Err(err) => {
                    eprintln!("tidefs live owner: accept failed: {err}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        // A connected client owns its stream. Close only the listener so
        // later connections cannot queue while admitted clients drain.
        drop(listener);
        #[cfg(feature = "block-volume")]
        stop_active_block_exports(&thread_block_export);
        for client in clients.drain(..) {
            let _ = client.join();
        }
    });

    Ok(LiveOwnerHandle {
        shutdown,
        export_completion,
        #[cfg(feature = "block-volume")]
        block_export,
        join: Some(join),
        endpoint: Some(LiveOwnerEndpoint { socket_path, manifest_path }),
    })
}

fn reap_finished_clients(clients: &mut Vec<JoinHandle<()>>) {
    let mut index = 0;
    while index < clients.len() {
        if clients[index].is_finished() {
            let client = clients.swap_remove(index);
            let _ = client.join();
        } else {
            index += 1;
        }
    }
}

fn prepare_socket_path(path: &Path) -> Result<(), String> {
    match UnixStream::connect(path) {
        Ok(_) => Err(format!(
            "live owner socket {} already has a listener",
            path.display()
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => {
            let _ = fs::remove_file(path);
            Ok(())
        }
    }
}

fn write_manifest(
    path: &Path,
    manifest: &LiveOwnerManifest,
    before_publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| format!("encode live owner manifest: {err}"))?;
    if bytes.len() > MAX_LIVE_OWNER_MANIFEST_BYTES {
        return Err(format!(
            "live owner manifest exceeds {MAX_LIVE_OWNER_MANIFEST_BYTES} bytes"
        ));
    }
    fs::write(&tmp, bytes)
        .map_err(|err| format!("write live owner manifest {}: {err}", tmp.display()))?;
    if let Err(error) = before_publish() {
        let cleanup = fs::remove_file(&tmp).map_err(|err| {
            format!("remove unpublished live owner manifest {}: {err}", tmp.display())
        });
        return combine_completion_results(Err(error), cleanup);
    }
    fs::rename(&tmp, path)
        .map_err(|err| format!("publish live owner manifest {}: {err}", path.display()))
}

fn cleanup_endpoint(socket_path: &Path, manifest_path: &Path) {
    let _ = cleanup_endpoint_result(socket_path, manifest_path);
}

fn cleanup_endpoint_result(socket_path: &Path, manifest_path: &Path) -> Result<(), String> {
    let mut errors = Vec::new();
    for (kind, path) in [("socket", socket_path), ("manifest", manifest_path)] {
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!(
                    "remove live owner {kind} {}: {error}",
                    path.display()
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; additionally "))
    }
}

fn combine_completion_results(
    first: Result<(), String>,
    second: Result<(), String>,
) -> Result<(), String> {
    match (first, second) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(other)) => Err(format!("{error}; additionally {other}")),
    }
}

const LIVE_OWNER_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const LIVE_OWNER_REQUEST_TIMEOUT_MESSAGE: &str = "live-owner request deadline elapsed";
const LIVE_OWNER_REPLY_POLL: Duration = Duration::from_millis(250);
const LIVE_OWNER_REPLY_DRAIN: Duration = Duration::from_secs(5);

struct RequestReader<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}

impl Read for RequestReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The socket timeout applies to each read, so set it from one budget.
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                LIVE_OWNER_REQUEST_TIMEOUT_MESSAGE,
            ));
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf)
    }
}

fn handle_client(
    mut stream: UnixStream,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    #[cfg(feature = "block-volume")] block_export: &SharedBlockExport,
    export_completion: &PoolExportCompletion,
    shutdown: &Arc<AtomicBool>,
) {
    let deadline = Instant::now() + LIVE_OWNER_REQUEST_TIMEOUT;
    let mut reader = BufReader::new(RequestReader { stream: &stream, deadline });
    let mut line = Vec::new();
    let response = match (&mut reader)
        .take(MAX_LIVE_POOL_ADMIN_REQUEST_BYTES as u64 + 1)
        .read_until(b'\n', &mut line)
    {
        _ if Instant::now() >= deadline => live_admin_malformed(LIVE_OWNER_REQUEST_TIMEOUT_MESSAGE),
        Ok(0) => live_admin_malformed("empty live-owner request"),
        Ok(bytes) if bytes > MAX_LIVE_POOL_ADMIN_REQUEST_BYTES => live_admin_malformed(format!(
            "live-owner request exceeds {MAX_LIVE_POOL_ADMIN_REQUEST_BYTES} bytes"
        )),
        Ok(_) if !line.ends_with(b"\n") => {
            live_admin_malformed("incomplete live-owner request: missing newline terminator")
        }
        Ok(_) => match std::str::from_utf8(&line)
            .map_err(|err| LivePoolAdminError::malformed(format!("read live-owner request: {err}")))
            .and_then(decode_live_pool_admin_request)
        {
            Ok(request) => dispatch_request(
                request,
                manifest,
                admin,
                #[cfg(feature = "block-volume")]
                block_export,
                #[cfg(feature = "block-volume")]
                Some(&stream),
                export_completion,
                shutdown,
            ),
            Err(err) => live_admin_typed_error(err),
        },
        Err(err) => live_admin_malformed(format!("read live-owner request: {err}")),
    };

    let mut out = serde_json::to_vec(&response).unwrap_or_else(|err| {
        format!(
            "{{\"version\":{},\"exit_code\":2,\"body\":{{\"kind\":\"error\",\"value\":{{\"message\":\"encode response: {err}\",\"machine_json\":null}}}}}}",
            LIVE_POOL_ADMIN_PROTOCOL_VERSION
        )
        .into_bytes()
    });
    out.push(b'\n');
    let _ = write_live_owner_reply(&mut stream, &out, shutdown);
}

fn write_live_owner_reply(
    stream: &mut UnixStream,
    mut reply: &[u8],
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let mut drain_deadline = None;
    while !reply.is_empty() {
        let now = Instant::now();
        if drain_deadline.is_none() && shutdown.load(Ordering::Acquire) {
            drain_deadline = Some(now + LIVE_OWNER_REPLY_DRAIN);
        }
        let remaining = drain_deadline.map_or(LIVE_OWNER_REPLY_POLL, |deadline| {
            deadline.saturating_duration_since(now).min(LIVE_OWNER_REPLY_POLL)
        });
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "live-owner reply drain deadline elapsed",
            ));
        }
        // Wake a blocked writer to observe shutdown, but do not limit an
        // active owner's response just because its client is slow.
        stream.set_write_timeout(Some(remaining))?;
        match stream.write(reply) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => reply = &reply[written..],
            Err(error) if matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn decode_live_pool_admin_request(line: &str) -> Result<LivePoolAdminRequest, LivePoolAdminError> {
    let value: serde_json::Value = serde_json::from_str(line).map_err(|err| {
        LivePoolAdminError::malformed(format!("decode live-owner request: {err}"))
    })?;

    let version = decode_live_pool_admin_version(&value)?;
    reject_unsupported_live_pool_admin_version(version)?;

    if let Some(command) = value
        .get("command")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_wire_command_parts)
    {
        LivePoolAdminCommand::from_parts(command.0, &command.1)?;
    }

    serde_json::from_value::<LivePoolAdminRequest>(value)
        .map_err(|err| LivePoolAdminError::malformed(format!("decode live-owner request: {err}")))
}

fn decode_live_pool_admin_version(value: &serde_json::Value) -> Result<u16, LivePoolAdminError> {
    let Some(version) = value.get("version") else {
        return Err(LivePoolAdminError::malformed(
            "decode live-owner request: missing version",
        ));
    };

    let Some(version) = version
        .as_u64()
        .and_then(|version| u16::try_from(version).ok())
    else {
        return Err(LivePoolAdminError::malformed(
            "decode live-owner request: malformed version",
        ));
    };

    Ok(version)
}

fn reject_unsupported_live_pool_admin_version(version: u16) -> Result<(), LivePoolAdminError> {
    if version != LIVE_POOL_ADMIN_PROTOCOL_VERSION {
        return Err(LivePoolAdminError::unsupported_version(version));
    }

    Ok(())
}

fn parse_wire_command_parts(command: &str) -> Option<(&str, String)> {
    let (command, operation) = command.split_once('_')?;
    Some((command, operation.replace('_', "-")))
}

fn dispatch_request(
    request: LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    #[cfg(feature = "block-volume")] block_export: &SharedBlockExport,
    #[cfg(feature = "block-volume")] attach_stream: Option<&UnixStream>,
    export_completion: &PoolExportCompletion,
    shutdown: &Arc<AtomicBool>,
) -> LivePoolAdminResponse {
    if let Err(err) = request.validate_version() {
        return live_admin_typed_error(err);
    }
    if request.output == LivePoolAdminOutput::SnapshotSpool
        && request.command != LivePoolAdminCommand::SnapshotExtract
    {
        return live_admin_malformed("stdout spool mode requires snapshot extract");
    }
    if let Err(response) = validate_request_pool_identity(&request, manifest) {
        return response;
    }
    // Accepting a stream does not admit its request. Check after reading and
    // validating the request, without interrupting dispatch already underway.
    if shutdown.load(Ordering::Acquire) {
        return LivePoolAdminResponse::error(1, "pool owner is shutting down");
    }

    if request.command == LivePoolAdminCommand::PoolStatus && request.args.0.contains_key("cache_only") {
        if let Err(error) = validate_request_arg_names(&request.args, &["cache_only", "activity_only"]) {
            return live_admin_typed_error(error);
        }
        match request_arg_bool(&request.args, "cache_only") {
            Ok(Some(true)) if request.output.wants_json() => {}
            Err(error) => return live_admin_typed_error(error),
            _ => return live_admin_malformed("'cache_only' requires true and JSON output"),
        }
        let activity_only = match request_arg_bool(&request.args, "activity_only") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return live_admin_typed_error(error),
        };
        return pool_read_cache_status(
            manifest, admin, activity_only,
            #[cfg(target_os = "linux")]
            export_completion.state.secondary.as_ref(),
        );
    }

    // Export itself waits for label handoff, and attach/detach use the
    // block roster. Joining those here would wait on the teardown itself.
    #[cfg(feature = "block-volume")]
    let _standalone_admin_request = if matches!(admin, LiveOwnerAdmin::StandaloneBlock { .. })
        && !matches!(
            request.command,
            LivePoolAdminCommand::PoolExport
                | LivePoolAdminCommand::BlockAttach
                | LivePoolAdminCommand::VolumeAttach
                | LivePoolAdminCommand::VolumeDetach
        ) {
        match export_completion.state.standalone_admin.admit(shutdown) {
            Some(guard) => Some(guard),
            None => return LivePoolAdminResponse::error(1, "pool owner is shutting down"),
        }
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    let mounted_mutation = match request.command {
        LivePoolAdminCommand::DeviceRemove => Some("device removal"),
        LivePoolAdminCommand::DeviceReplace => Some("device replacement"),
        LivePoolAdminCommand::PoolRepair => Some("repair"),
        _ => None,
    };
    #[cfg(target_os = "linux")]
    let topology_refusal = |code, message: String| {
        if request.command == LivePoolAdminCommand::PoolRepair && request.output.wants_json() {
            pool_repair_admission_json(manifest, "PoolDatasetOwner", code, &message)
        } else {
            LivePoolAdminResponse::error(1, message)
        }
    };
    // Lock block admission before the filesystem inventory, as export does.
    // Keep both guards through dispatch so no sibling can attach while the
    // owner repairs or relocates selected receipts.
    #[cfg(all(target_os = "linux", feature = "block-volume"))]
    let topology_exports = if mounted_mutation.is_some()
        && matches!(admin, LiveOwnerAdmin::Fuse { .. })
    {
        let Ok(exports) = block_export.state.lock() else {
            return LivePoolAdminResponse::error(1, "active block export lock poisoned");
        };
        Some(exports)
    } else {
        None
    };

    #[cfg(all(target_os = "linux", feature = "block-volume"))]
    let block_attachment_refusal = |operation| {
        (!topology_exports.as_deref().is_some_and(BlockExportActivity::is_quiescent_for_topology))
            .then(|| topology_refusal(
                "block-attachments-not-quiescent",
                format!("{operation} requires all block attachments to be closed cleanly"),
            ))
    };

    // These pool-wide mutations currently reconcile against exactly one
    // mounted engine. Serialize them with attachment and refuse while
    // another carrier can hold dirty filesystem state or cached receipts.
    #[cfg(target_os = "linux")]
    let _topology_guard = if matches!(
        request.command,
        LivePoolAdminCommand::DeviceRemove
            | LivePoolAdminCommand::DeviceReplace
            | LivePoolAdminCommand::DeviceRebuild
            | LivePoolAdminCommand::PoolRepair
    ) {
        if let Some(mounts) = &export_completion.state.secondary {
            let Ok(mounts) = mounts.lock() else {
                return LivePoolAdminResponse::error(1, "secondary filesystem mount lock poisoned");
            };
            if let Some(operation) = mounted_mutation.filter(|_| mounts.root_policy.is_some()) {
                // Preserve the typed refusal for an explicitly read-only import.
                if let Some(response) = read_only_pool_repair_gate(&request, manifest) {
                    return response;
                }
                if shutdown.load(Ordering::Acquire)
                    || manifest.read_only
                    || !mounts.sole_writable_root_is_serving()
                {
                    return topology_refusal(
                        "writable-root-required",
                        format!(
                            "pool-wide repair or device changes require a single filesystem mount; \
                             {operation} needs the live writable root",
                        ),
                    );
                }
                #[cfg(feature = "block-volume")]
                if let Some(response) = block_attachment_refusal(operation) {
                    return response;
                }
            } else if !mounts.mounts.is_empty() {
                return topology_refusal(
                    "single-filesystem-required",
                    "pool-wide repair or device changes require a single filesystem mount".into(),
                );
            } else if let (Some(operation), Some(primary)) = (mounted_mutation, &mounts.primary_mount) {
                if let Some(response) = read_only_pool_repair_gate(&request, manifest) {
                    return response;
                }
                if !manifest.rebuild_only {
                    if !primary.is_visible_for_report() {
                        return topology_refusal(
                            "visible-direct-mount-required",
                            format!("{operation} requires a visible direct filesystem mount"),
                        );
                    }
                    if let Err(error) = mounts.close_result() {
                        return topology_refusal(
                            "filesystem-close-failed",
                            format!("{operation} requires all filesystems to close cleanly: {error}"),
                        );
                    }
                    #[cfg(feature = "block-volume")]
                    if let Some(response) = block_attachment_refusal(operation) {
                        return response;
                    }
                }
            }
            Some(mounts)
        } else {
            None
        }
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    let mut cache_report = None;
    #[cfg(not(target_os = "linux"))]
    let cache_report = matches!(request.command, LivePoolAdminCommand::PoolStatus)
        .then(|| admin.primary_cache_report()).flatten();
    #[cfg(target_os = "linux")]
    let mut filesystem_close_error = None;
    #[cfg(not(target_os = "linux"))]
    let filesystem_close_error = None;
    // Standalone block owners use this field for their ublk locator.
    let has_filesystem_mount = manifest.owner_kind == "fuse" && !manifest.mountpoint.is_empty();
    #[cfg(target_os = "linux")]
    let mut has_filesystem_mount = has_filesystem_mount;
    #[cfg(target_os = "linux")]
    let current_manifest = if matches!(request.command,
        LivePoolAdminCommand::PoolStatus | LivePoolAdminCommand::PoolImport | LivePoolAdminCommand::PoolDestroy
    ) {
        if let Some(mounts) = &export_completion.state.secondary {
            match mounts.try_lock() {
                Ok(mounts) => {
                    let status = request.command == LivePoolAdminCommand::PoolStatus;
                    if status {
                        cache_report = mounts.cache_report(admin);
                        filesystem_close_error = mounts.close_result().err();
                    } else if request.command == LivePoolAdminCommand::PoolDestroy {
                        // The reported mountpoint describes the root only.
                        // A child can keep a filesystem carrier active without it.
                        has_filesystem_mount = mounts.primary_mount.is_some()
                            || mounts.mounts.iter().any(|mount| !mount.session.finished());
                    } else if matches!(pool_import_request_args(&request.args), Ok((_, true, None))) {
                        if let Err(error) = mounts.close_result() {
                            return LivePoolAdminResponse::error(1, format!(
                                "import --no-mount requires a clean filesystem close: {error}"
                            ));
                        }
                        if mounts.primary_mount.is_none() && !mounts.mounts.is_empty()
                            && mounts.mounts.iter().all(|mount| mount.session.finished())
                        {
                            return LivePoolAdminResponse::error(1,
                                "a filesystem carrier has not closed; run filesystem umount before retrying import --no-mount");
                        }
                        has_filesystem_mount = mounts.primary_mount.is_some() || !mounts.mounts.is_empty();
                    }
                    // Report only a visible path. An owner with a hidden
                    // carrier can still have mounted filesystems.
                    if mounts.root_policy.is_some() {
                        let mut current = manifest.clone();
                        current.mountpoint = mounts
                            .mounts
                            .iter()
                            .find(|mount| {
                                mount.primary
                                    && !mount.session.finished()
                                    && mount.unmount.is_visible_for_report()
                            })
                            .map_or_else(String::new, |mount| mount.unmount.path.display().to_string());
                        Some(current)
                    } else if mounts
                        .primary_mount
                        .as_ref()
                        .is_some_and(|primary| !primary.is_visible_for_report())
                    {
                        // Direct local mounts keep a separate captured primary.
                        // Its manifest path is not a visibility observation.
                        let mut current = manifest.clone();
                        current.mountpoint.clear();
                        Some(current)
                    } else {
                        None
                    }
                }
                Err(_) if request.command == LivePoolAdminCommand::PoolDestroy => {
                    return pool_destroy_refused(&request, manifest, None);
                }
                Err(std::sync::TryLockError::WouldBlock)
                    if request.command == LivePoolAdminCommand::PoolImport =>
                {
                    return live_admin_typed_error(LivePoolAdminError::owner_busy("pool", "import"));
                }
                Err(std::sync::TryLockError::WouldBlock) => return pool_status_owner_busy(),
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
                }
            }
        } else {
            if matches!(request.command, LivePoolAdminCommand::PoolStatus) {
                cache_report = admin.primary_cache_report();
            }
            None
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let manifest = current_manifest.as_ref().unwrap_or(manifest);

    match request.command {
        LivePoolAdminCommand::PoolStatus => pool_status(
            &request, manifest, admin, cache_report, filesystem_close_error.as_deref(),
            #[cfg(feature = "block-volume")]
            block_export,
        ),
        LivePoolAdminCommand::PoolImport => already_owned(&request, manifest, has_filesystem_mount),
        LivePoolAdminCommand::FilesystemMount => {
            mount_secondary_filesystem_request(&request, manifest, export_completion, shutdown)
        }
        LivePoolAdminCommand::FilesystemUnmount => {
            unmount_filesystem_request(&request, manifest, export_completion, shutdown)
        }
        LivePoolAdminCommand::PoolExport => pool_export(
            &request,
            manifest,
            #[cfg(feature = "block-volume")]
            block_export,
            export_completion,
            shutdown,
        ),
        LivePoolAdminCommand::PoolDestroy => pool_destroy_refused(&request, manifest, Some(has_filesystem_mount)),
        LivePoolAdminCommand::SnapshotPruneScheduled => {
            if let Err(error) = validate_request_arg_names(&request.args, &["action"]) {
                return live_admin_typed_error(error);
            }
            let action = match required_request_arg_str(&request.args, "action") {
                Ok(action @ ("policy" | "plan" | "enable" | "disable" | "status" | "refusals" | "results")) => action,
                Ok(_) => return live_admin_malformed("unknown scheduled snapshot prune action"),
                Err(error) => return live_admin_typed_error(error),
            };
            LivePoolAdminResponse::error(1, format!(
                "scheduled snapshot prune {action} is not implemented; no changes made"
            ))
        }
        LivePoolAdminCommand::SnapshotCreate
        | LivePoolAdminCommand::SnapshotDestroy
        | LivePoolAdminCommand::SnapshotRollback
        | LivePoolAdminCommand::SnapshotBookmarkCreate
        | LivePoolAdminCommand::SnapshotBookmarkDelete
        | LivePoolAdminCommand::SnapshotHold
        | LivePoolAdminCommand::SnapshotRelease
        | LivePoolAdminCommand::SnapshotPrune => snapshot_mutation(
            &request,
            admin,
            export_completion,
            shutdown,
            #[cfg(feature = "block-volume")]
            block_export,
        ),
        LivePoolAdminCommand::SnapshotHolds
            if request.args.0.contains_key("target")
                || !matches!(request.args.0.get("name"), None | Some(LivePoolAdminArg::Null)) => snapshot_mutation(
            &request,
            admin,
            export_completion,
            shutdown,
            #[cfg(feature = "block-volume")]
            block_export,
        ),
        #[cfg(feature = "block-volume")]
        LivePoolAdminCommand::DatasetResize
        | LivePoolAdminCommand::DatasetRename
        | LivePoolAdminCommand::DatasetDestroy
        | LivePoolAdminCommand::SnapshotCloneCreate
        | LivePoolAdminCommand::SnapshotCloneDelete
        | LivePoolAdminCommand::SnapshotClonePromote => {
            volume_lifecycle_mutation(&request, admin, shutdown, block_export)
        }
        #[cfg(not(feature = "block-volume"))]
        LivePoolAdminCommand::DatasetResize
        | LivePoolAdminCommand::DatasetRename
        | LivePoolAdminCommand::DatasetDestroy
        | LivePoolAdminCommand::SnapshotCloneCreate
        | LivePoolAdminCommand::SnapshotCloneDelete
        | LivePoolAdminCommand::SnapshotClonePromote => delegate_admin_request(&request, admin),
        LivePoolAdminCommand::DatasetCreate => {
            create_dataset_request(&request, manifest, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::DatasetDefrag => {
            let name = match required_request_arg_str(&request.args, "name") {
                Ok(name) => name,
                Err(error) => return live_admin_typed_error(error),
            };
            mounted_filesystem_request(&request, name, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::VolumeScrub => volume_scrub(&request, manifest, admin, shutdown),
        LivePoolAdminCommand::BlockLocalPacks => {
            #[cfg(all(feature = "block-volume", target_os = "linux"))]
            if let Some(control) = &export_completion.state.standalone_named_packs {
                return named_local_packs(&request, control);
            }
            unsupported_admin_command_response(&request)
        }
        LivePoolAdminCommand::SnapshotScrub => {
            snapshot_scrub(&request, manifest, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::SnapshotExtract => {
            snapshot_extract(&request, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::SnapshotList => {
            snapshot_inventory(&request, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::SnapshotHolds
            if matches!(request.args.0.get("name"), None | Some(LivePoolAdminArg::Null)) =>
        {
            snapshot_inventory(&request, admin, export_completion, shutdown)
        }
        #[cfg(feature = "replication-io")]
        LivePoolAdminCommand::SnapshotSend => {
            snapshot_send(&request, admin, export_completion, shutdown)
        }
        #[cfg(not(feature = "replication-io"))]
        LivePoolAdminCommand::SnapshotSend => delegate_admin_request(&request, admin),
        LivePoolAdminCommand::DatasetList => match admin {
            LiveOwnerAdmin::Fuse { pool_owner, .. } => {
                #[cfg(target_os = "linux")]
                if let Some(registry) = &export_completion.state.secondary {
                    let (primary, paths) = match registry.try_lock() {
                        Ok(mounts) => mounts.visible_dataset_paths(),
                        // Catalog inventory need not wait for mount or export
                        // to finish. Do not report paths we cannot observe.
                        Err(std::sync::TryLockError::WouldBlock) => (None, BTreeMap::new()),
                        Err(std::sync::TryLockError::Poisoned(_)) => {
                            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
                        }
                    };
                    return pool_owner.list_live_datasets(&request, primary.as_deref(), &paths);
                }
                pool_owner.list_live_datasets(
                    &request,
                    (!manifest.mountpoint.is_empty()).then_some(manifest.mountpoint.as_str()),
                    &BTreeMap::new(),
                )
            }
            #[cfg(feature = "block-volume")]
            LiveOwnerAdmin::StandaloneBlock { .. } => delegate_admin_request(&request, admin),
        },
        LivePoolAdminCommand::DatasetSetStrategy
        | LivePoolAdminCommand::DatasetUpgrade
        | LivePoolAdminCommand::DatasetGet
        | LivePoolAdminCommand::DatasetSet
        | LivePoolAdminCommand::DatasetListProps
        | LivePoolAdminCommand::DatasetSealKey
        | LivePoolAdminCommand::DatasetRotateKey
        | LivePoolAdminCommand::SnapshotHold
        | LivePoolAdminCommand::SnapshotRelease
        | LivePoolAdminCommand::SnapshotHolds
        | LivePoolAdminCommand::PerformanceAdmissionSnapshot => {
            delegate_admin_request(&request, admin)
        }
        LivePoolAdminCommand::PoolGet | LivePoolAdminCommand::PoolListProps
        | LivePoolAdminCommand::DeviceGet | LivePoolAdminCommand::SnapshotGet => match admin {
            LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner.handle_live_pool_owner_admin_request(&request),
            #[cfg(feature = "block-volume")]
            LiveOwnerAdmin::StandaloneBlock { .. } => delegate_admin_request(&request, admin),
        },
        LivePoolAdminCommand::PoolScrub => {
            pool_scrub(&request, manifest, admin, export_completion, shutdown)
        }
        LivePoolAdminCommand::PoolSet
        | LivePoolAdminCommand::PoolIntegrityCheck
        | LivePoolAdminCommand::DeviceStatus
        | LivePoolAdminCommand::DeviceOffline
        | LivePoolAdminCommand::DeviceOnline
        | LivePoolAdminCommand::DeviceRemove
        | LivePoolAdminCommand::DeviceReplace
        | LivePoolAdminCommand::DeviceRebuild => match admin {
            LiveOwnerAdmin::Fuse { pool_owner, .. } => {
                pool_owner.handle_live_pool_owner_admin_request(&request)
            }
            #[cfg(feature = "block-volume")]
            LiveOwnerAdmin::StandaloneBlock { .. } => unsupported_admin_command_response(&request),
        },
        LivePoolAdminCommand::PoolRepair => match admin {
            LiveOwnerAdmin::Fuse { pool_owner, .. } => {
                if let Some(response) = read_only_pool_repair_gate(&request, manifest) {
                    response
                } else {
                    pool_owner.handle_live_pool_owner_admin_request(&request)
                }
            }
            #[cfg(feature = "block-volume")]
            LiveOwnerAdmin::StandaloneBlock { .. } => unsupported_admin_command_response(&request),
        },
        #[cfg(feature = "block-volume")]
        LivePoolAdminCommand::BlockAttach | LivePoolAdminCommand::VolumeAttach => block_attach(
            &request,
            manifest,
            admin,
            block_export,
            attach_stream,
            shutdown,
        ),
        #[cfg(feature = "block-volume")]
        LivePoolAdminCommand::VolumeDetach => detach_volume(&request, manifest, block_export),
        #[cfg(not(feature = "block-volume"))]
        LivePoolAdminCommand::BlockAttach
        | LivePoolAdminCommand::VolumeAttach
        | LivePoolAdminCommand::VolumeDetach => {
            unsupported_admin_command_response(&request)
        }
    }
}

#[cfg(all(feature = "block-volume", target_os = "linux"))]
fn named_local_packs(
    request: &LivePoolAdminRequest,
    control: &tidefs_block_volume_adapter_daemon::storage_backend::NamedPackControl,
) -> LivePoolAdminResponse {
    use tidefs_block_volume_adapter_daemon::storage_backend::NamedPackAction;
    let parse = || -> Result<_, LivePoolAdminError> {
        let volume = required_request_arg_str(&request.args, "volume")?;
        let instance = request_arg_str(&request.args, "instance")?;
        let action = match required_request_arg_str(&request.args, "action")? {
            "status" => NamedPackAction::Status,
            "configure" => NamedPackAction::Configure(required_request_arg_str(&request.args, "directory")?.into()),
            kind @ ("move" | "coalesce") => {
                let chunk = request_arg_u64(&request.args, "chunk")?
                    .ok_or_else(|| LivePoolAdminError::malformed("local-pack placement requires chunk"))?;
                if kind == "move" { NamedPackAction::Move(chunk) } else { NamedPackAction::Coalesce(chunk) }
            }
            "retire" => {
                let key = required_request_arg_str(&request.args, "key")?;
                let key = blake3::Hash::from_hex(key).map_err(|_| LivePoolAdminError::malformed(
                    "local-pack retire requires a 64-digit hexadecimal key",
                ))?;
                NamedPackAction::Retire(tidefs_local_object_store::ObjectKey::from_bytes32(*key.as_bytes()))
            }
            _ => return Err(LivePoolAdminError::malformed("unknown local-pack action")),
        };
        Ok((volume, instance, action))
    };
    let (volume, instance, action) = match parse() {
        Ok(parsed) => parsed,
        Err(error) => return live_admin_typed_error(error),
    };
    match control.request(volume, action, instance) {
        Ok(result) if request.output.wants_json() => LivePoolAdminResponse::ok_machine_json(json!({
            "pool": request.pool, "volume": volume, "instance": control.instance(),
            "directory": result.directory, "moved": result.moved, "retired": result.retired,
            "coalescing_turn": result.coalescing_turn, "coalescing_chunk": result.coalescing_chunk,
            "retirement_candidates": result.retirement_candidates.as_ref().map(|keys|
                keys.iter().map(ToString::to_string).collect::<Vec<_>>()),
            "publication_requires_reopen": result.publication_requires_reopen,
        }).to_string()),
        Ok(result) => {
            let directory = result.directory.as_deref().and_then(Path::to_str).unwrap_or("not configured");
            let moved = match result.moved { Some(true) => "; moved", Some(false) => "; nothing to move", None => "" };
            let retired = match result.retired {
                Some(true) => "; retired",
                Some(false) => "; already absent",
                None => "",
            };
            let candidates = match result.retirement_candidates {
                Some(keys) if keys.is_empty() => "; no coalescing work".to_owned(),
                Some(keys) => format!("; former packs (may still be retained): {}",
                    keys.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")),
                None => String::new(),
            };
            let coalescing = match (result.coalescing_turn, result.coalescing_chunk) {
                (Some(turn), Some(chunk)) => format!("; coalescing turn {turn} (chunk {chunk})"),
                _ => String::new(),
            };
            let fenced = if result.publication_requires_reopen { "; publication fenced (recovery required)" } else { "" };
            LivePoolAdminResponse::ok_text(format!("Local packs for {}/{volume}: {directory}{moved}{retired}{coalescing}{candidates}{fenced}\nAttachment instance: {}", request.pool, control.instance()))
        }
        Err(error) => LivePoolAdminResponse::error(1, format!("block local-packs: {error}")),
    }
}

fn read_only_pool_repair_gate(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
) -> Option<LivePoolAdminResponse> {
    if request.command != LivePoolAdminCommand::PoolRepair || !manifest.read_only {
        return None;
    }

    let message = format!(
        "mounted Pool owner for '{}' is read-only; remount it writable before repair",
        manifest.pool_name
    );
    if request.output.wants_json() {
        return Some(pool_repair_admission_json(manifest, "mounted PoolDatasetOwner", "read-only-owner", &message));
    }

    Some(LivePoolAdminResponse::command_report_text(
        1,
        format!(
            "pool repair: {}\n  source:                 live owner (mounted PoolDatasetOwner)\n  outcome:                refused\n  repair attempt:         no\n  writeback:              none\n  receipt publication:    not-attempted\n  comparison:             not established\n  subject:                not established\n  object:                 not established\n  clean source:           device not established\n  corrupt target:         device not established\n  receipt generation:     not established -> not established\n  authenticated root:     not-started\n  re-scrub:               not run\n  refusal:                read-only-owner: {message}",
            manifest.pool_name
        ),
    ))
}

fn pool_repair_admission_json(
    manifest: &LiveOwnerManifest,
    owner_state: &str,
    code: &str,
    message: &str,
) -> LivePoolAdminResponse {
    LivePoolAdminResponse::command_report_machine_json(
        1,
        json!({
            "pool": manifest.pool_name,
            "pool_name": manifest.pool_name,
            "pool_uuid": manifest.pool_uuid,
            "pass": false,
            "state_source": "live-owner",
            "owner_state": owner_state,
            "outcome": "refused",
            "repair_attempted": false,
            "repair_completed": false,
            "repair_writeback": false,
            "receipt_publication": "not-attempted",
            "refusal": {
                "code": code,
                "message": message,
            },
            "failure": serde_json::Value::Null,
            "initial_scrub": serde_json::Value::Null,
            "comparison": serde_json::Value::Null,
            "previous_receipt_generation": serde_json::Value::Null,
            "replacement_receipt_generation": serde_json::Value::Null,
            "clean_source": serde_json::Value::Null,
            "corrupt_target": serde_json::Value::Null,
            "authenticated_root_published": false,
            "authenticated_root_state": "not-started",
            "re_scrub": serde_json::Value::Null,
        })
        .to_string(),
    )
}

#[cfg(feature = "block-volume")]
#[derive(Clone)]
struct ActiveBlockExport {
    volume: String,
    shutdown: Arc<AtomicBool>,
}

#[cfg(feature = "block-volume")]
type SharedBlockExport = Arc<BlockExportState>;

#[cfg(feature = "block-volume")]
struct BlockExportState {
    // Only the standalone owner's original disk can outlive that owner and
    // be resumed. All other attachments share the fresh-only carrier.
    original: Option<String>,
    state: Mutex<BlockExportActivity>,
    idle: Condvar,
}

#[cfg(feature = "block-volume")]
struct BlockExportActivity {
    active: BTreeMap<String, BlockAttachment>,
    closing: bool,
    first_error: Option<String>,
}

#[cfg(all(target_os = "linux", feature = "block-volume"))]
impl BlockExportActivity {
    fn is_quiescent_for_topology(&self) -> bool {
        !self.closing && self.active.is_empty() && self.first_error.is_none()
    }
}

#[cfg(feature = "block-volume")]
struct BlockAttachment {
    shutdown: Arc<AtomicBool>,
    device: Option<u32>,
    stop: Option<std::sync::mpsc::Sender<StandaloneExportRequest>>,
    close_waker: Option<QueueWaker>,
    detached: Option<std::sync::mpsc::Sender<Result<(), String>>>,
}

#[cfg(feature = "block-volume")]
impl BlockExportState {
    fn new(active: Option<ActiveBlockExport>) -> Self {
        Self {
            original: active.as_ref().map(|export| export.volume.clone()),
            state: Mutex::new(BlockExportActivity {
                active: active
                    .into_iter()
                    .map(|export| (export.volume, BlockAttachment { shutdown: export.shutdown, device: None, stop: None, close_waker: None, detached: None }))
                    .collect(),
                closing: false,
                first_error: None,
            }),
            idle: Condvar::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SnapshotSourceKind {
    MountedFilesystem,
    Volume,
}

fn snapshot_inventory(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    #[cfg(target_os = "linux")]
    if let (LiveOwnerAdmin::Fuse { pool_owner, .. }, Some(inventory)) = (admin, &completion.state.secondary) {
        let Ok(mounts) = inventory.lock() else {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let mut visible = Vec::new();
        if !mounts.mounts.is_empty() {
            let table = match fs::read("/proc/self/mountinfo") {
                Ok(table) => table,
                Err(error) => {
                    let (_, operation) = request.command.parts();
                    return LivePoolAdminResponse::error(1, format!("snapshot {operation}: read mountinfo: {error}"));
                }
            };
            let rows: Vec<_> = mountinfo_rows(&table).collect();
            visible.extend(mounts.visible_secondary_mounts(&rows).map(|mount| mount.dataset_id));
        }
        return if request.command == LivePoolAdminCommand::SnapshotHolds {
            pool_owner.live_snapshot_holds(&request.args, &visible)
        } else {
            pool_owner.live_snapshot_list(&visible, request.output.wants_json(), request.byte_units)
        };
    }
    let _ = (completion, shutdown);
    delegate_admin_request(request, admin)
}

#[cfg(feature = "replication-io")]
fn snapshot_send(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    let owner = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner,
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => return delegate_admin_request(request, admin),
    };
    let send = |source: &SharedPoolDatasetOwner| {
        source
            .handle_live_snapshot_send_request(request)
            .unwrap_or_else(|_| unsupported_admin_command_response(request))
    };

    #[cfg(target_os = "linux")]
    if let Some(inventory) = &completion.state.secondary {
        // Only the file destination uses the mounted source today. Leave
        // malformed and unsupported remote requests to the existing planner.
        if matches!(request.args.0.get("output"), Some(LivePoolAdminArg::String(_)))
            && !matches!(request.args.0.get("target_addr"), Some(LivePoolAdminArg::String(_)))
        {
            let Ok(mounts) = inventory.lock() else {
                return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
            };
            if shutdown.load(Ordering::Acquire) {
                return LivePoolAdminResponse::error(1, "pool owner is shutting down");
            }
            // A Pool-scoped send selects the root, not the first attachment.
            // Hold the registry, not the FUSE engine: output can call back
            // into this Pool while the selected mount stays attached.
            let root = *tidefs_pool_runtime::ROOT_DATASET_ID.as_bytes();
            if let Some(mount) = mounts.mounts.iter().find(|mount| mount.dataset_id == root) {
                if mount.session.request_loop_stopped() || !mount.unmount.is_visible_for_report() {
                    return filesystem_snapshot_unmounted("root");
                }
                return send(&mount.owner);
            }
            if !mounts
                .primary_mount
                .as_ref()
                .is_some_and(FuseExportUnmount::is_visible_for_report)
                || owner.borrow().mounted_dataset_id() != root
            {
                return filesystem_snapshot_unmounted("root");
            }
            return send(owner);
        }
    }
    let _ = (completion, shutdown);
    send(owner)
}

fn snapshot_extract(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    let primary = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner,
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => return delegate_admin_request(request, admin),
    };
    let extract = |owner: &SharedPoolDatasetOwner| {
        // Do not take the FUSE engine lock: output may be on this mount.
        owner.handle_live_snapshot_extract_request(request)
            .unwrap_or_else(|_| unsupported_admin_command_response(request))
    };
    let source = match required_request_arg_str(&request.args, "target")
        .and_then(canonical_snapshot_source)
    {
        Ok(source) => source,
        Err(error) => return live_admin_typed_error(error),
    };
    #[cfg(target_os = "linux")]
    if let Some(inventory) = &completion.state.secondary {
        // Keep the selected attachment alive, including when output is on
        // that mount. Its FUSE callbacks do not need the mount registry lock.
        let Ok(mounts) = inventory.lock() else {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let (source_id, primary_id) = {
            let owner = mounts.primary.borrow();
            let Ok(source_id) = owner.dataset_catalog().lookup(source) else {
                return filesystem_snapshot_unmounted(source);
            };
            (*source_id.as_bytes(), owner.mounted_dataset_id())
        };
        if let Some(mount) = mounts.mounts.iter().find(|mount| mount.dataset_id == source_id) {
            if mount.session.finished() || !mount.unmount.is_visible_for_report() {
                return filesystem_snapshot_unmounted(source);
            }
            return extract(&mount.owner);
        }
        if primary_id != source_id
            || !mounts.primary_mount.as_ref().is_some_and(FuseExportUnmount::is_visible_for_report)
        {
            return filesystem_snapshot_unmounted(source);
        }
        return extract(primary);
    }
    let _ = (completion, shutdown, source);
    // Without a mount registry the selected owner's handler still checks the
    // target against its exact mounted dataset under the read guard.
    extract(primary)
}

fn pool_scrub(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    let primary = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner,
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => return unsupported_admin_command_response(request),
    };
    let not_mounted = || {
        LivePoolAdminResponse::error(1, "root filesystem is not mounted by this live owner")
    };
    #[cfg(target_os = "linux")]
    if let Some(registry) = &completion.state.secondary {
        // Hold the registry through the read-only scan so an owner-driven
        // detach cannot retire the selected attachment underneath it.
        let Ok(mounts) = registry.lock() else {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let root = *tidefs_pool_runtime::ROOT_DATASET_ID.as_bytes();
        if let Some(mount) = mounts.mounts.iter().find(|mount| mount.dataset_id == root) {
            if mount.session.request_loop_stopped() || !mount.unmount.is_visible_for_report() {
                return not_mounted();
            }
            return mount.owner.handle_live_pool_owner_admin_request(request);
        }
        if !mounts
            .primary_mount
            .as_ref()
            .is_some_and(FuseExportUnmount::is_visible_for_report)
            || primary.borrow().mounted_dataset_id() != root
        {
            return not_mounted();
        }
        return primary.handle_live_pool_owner_admin_request(request);
    }
    let _ = (completion, shutdown);
    // Owners without the local mount registry retain their existing carrier
    // admission; the filesystem handler still requires the canonical root.
    if manifest.mountpoint.is_empty() {
        return not_mounted();
    }
    primary.handle_live_pool_owner_admin_request(request)
}

fn snapshot_scrub(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    if let Err(error) = validate_request_arg_names(&request.args, &["target"]) {
        return live_admin_typed_error(error);
    }
    let target = match required_request_arg_str(&request.args, "target") {
        Ok(target) => target,
        Err(error) => return live_admin_typed_error(error),
    };
    let source = match canonical_snapshot_source(target) {
        Ok(source) => source,
        Err(error) => return live_admin_typed_error(error),
    };
    // No second import, filesystem engine lock, or export admission. The
    // committed root stays pinned across turns even if its name disappears.
    let mut resolved_volume = false;
    let begin = volume_scrub_turn(admin, shutdown, |runtime| {
        let begin = runtime.begin_volume_snapshot_scrub(target);
        // If admission failed, only name a volume scope when this same
        // owner turn established the kind. An unresolved snapshot is not
        // necessarily from a volume.
        if begin.is_err() {
            resolved_volume = matches!(
                runtime.dataset_catalog().dataset_type(source),
                Ok(DatasetType::Volume)
            );
        }
        begin
    });
    let (result, scope_known) = match begin {
        Ok(Some(scrub)) => (finish_volume_scrub(admin, shutdown, scrub), true),
        Ok(None) => return mounted_filesystem_request(request, source, admin, completion, shutdown),
        Err(error) => (Err(error), resolved_volume),
    };
    report_volume_scrub(request, target, result, scope_known, manifest)
}

fn volume_scrub(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    if let Err(error) = validate_request_arg_names(&request.args, &["volume"]) {
        return live_admin_typed_error(error);
    }
    let target = match required_request_arg_str(&request.args, "volume") {
        Ok(target) => target,
        Err(error) => return live_admin_typed_error(error),
    };
    let result = volume_scrub_turn(admin, shutdown, |runtime| runtime.begin_volume_scrub(target))
        .and_then(|scrub| finish_volume_scrub(admin, shutdown, scrub));
    report_volume_scrub(request, target, result, true, manifest)
}

fn finish_volume_scrub(
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    mut scrub: tidefs_pool_runtime::VolumeScrub,
) -> Result<tidefs_pool_runtime::VolumeScrubReport, String> {
    loop {
        match volume_scrub_turn(admin, shutdown, |runtime| scrub.step(runtime))? {
            Some(report) => return Ok(report),
            None => thread::yield_now(),
        }
    }
}

fn report_volume_scrub(
    request: &LivePoolAdminRequest,
    target: &str,
    result: Result<tidefs_pool_runtime::VolumeScrubReport, String>,
    scope_known: bool,
    owner: &LiveOwnerManifest,
) -> LivePoolAdminResponse {
    let (scope, scope_text, kind) = if request.command == LivePoolAdminCommand::VolumeScrub {
        ("committed-volume", "committed volume", "committed")
    } else {
        ("retained-volume-snapshot", "retained volume snapshot", "retained")
    };
    let exit = i32::from(result.is_err());
    if request.output.wants_json() {
        let report = result.as_ref().ok();
        let output = json!({
            "pool": owner.pool_name,
            "pool_name": owner.pool_name,
            "pool_uuid": owner.pool_uuid,
            "target": format!("{}/{}", owner.pool_name, target),
            "scope": scope_known.then_some(scope),
            "pass": exit == 0,
            "state_source": "live-owner",
            "repair_attempted": false,
            "snapshot_generation": report.and_then(|r| r.snapshot_generation),
            "volume_generation": report.map(|r| r.volume_generation),
            "map_nodes": report.map(|r| r.map_nodes),
            "span_leaves": report.map(|r| r.span_leaves),
            "payloads": report.map(|r| r.payloads),
            "scan_error": result.as_ref().err(),
        });
        return LivePoolAdminResponse::command_report_machine_json(exit, output.to_string());
    }
    let (command, operation) = request.command.parts();
    let mut subject = format!("{command} {operation}: {}/{target}", request.pool);
    if scope_known {
        use std::fmt::Write as _;
        let _ = write!(subject, "\n  scope: {scope_text}");
    }
    let text = match result {
        Ok(report) => format!("{subject}\n  pass: yes ({kind} volume generation {})\n  verified: {} map nodes, {} span leaves, {} payload references\n  repair: not attempted",
            report.volume_generation, report.map_nodes, report.span_leaves, report.payloads),
        Err(error) => format!("{subject}\n  pass: no\n  scan error: {error}\n  repair: not attempted"),
    };
    LivePoolAdminResponse::command_report_text(exit, text)
}

fn volume_scrub_turn<T>(
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    verify: impl FnOnce(&tidefs_pool_runtime::PoolRuntime) -> tidefs_pool_runtime::Result<T>,
) -> Result<T, String> {
    let checked = |runtime: &tidefs_pool_runtime::PoolRuntime| {
        if shutdown.load(Ordering::Acquire) {
            return Err("Pool owner is shutting down".to_string());
        }
        verify(runtime).map_err(|error| error.to_string())
    };
    match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => checked(pool_owner.borrow().pool_runtime()),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { runtime } => {
            let guard = runtime.lock().map_err(|_| "shared Pool runtime lock poisoned".to_string())?;
            checked(&guard)
        }
    }
}

fn snapshot_mutation(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
    #[cfg(feature = "block-volume")] block_export: &SharedBlockExport,
) -> LivePoolAdminResponse {
    let bookmark_edit = matches!(
        request.command,
        LivePoolAdminCommand::SnapshotBookmarkCreate
            | LivePoolAdminCommand::SnapshotBookmarkDelete
    );
    let hold = matches!(request.command, LivePoolAdminCommand::SnapshotHold
        | LivePoolAdminCommand::SnapshotRelease | LivePoolAdminCommand::SnapshotHolds);
    let legacy_hold = hold && !request.args.0.contains_key("target");
    if legacy_hold {
        if let Err(error) = required_request_arg_str(&request.args, "name") {
            return live_admin_typed_error(error);
        }
    }
    let requires_mounted_filesystem = bookmark_edit || request.command == LivePoolAdminCommand::SnapshotPrune || legacy_hold;
    let root_only = request.command == LivePoolAdminCommand::SnapshotPrune
        || legacy_hold || (bookmark_edit && !request.args.0.contains_key("target"));
    let source = if root_only {
        if !matches!(admin, LiveOwnerAdmin::Fuse { .. }) {
            return filesystem_snapshot_unmounted("root");
        }
        "root"
    } else {
        match required_request_arg_str(&request.args, "target").and_then(canonical_snapshot_source) {
            Ok(source) => source,
            Err(error) => return live_admin_typed_error(error),
        }
    };
    #[cfg(target_os = "linux")]
    if let Some(inventory) = &completion.state.secondary {
        let Ok(mounts) = inventory.lock() else {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let (source_id, primary_id) = {
            let owner = mounts.primary.borrow();
            (owner.dataset_catalog().lookup(source).ok(), owner.mounted_dataset_id())
        };
        if let Some(source_id) = source_id {
            // Hold the registry lock across the mutation; checked carriers cannot
            // be detached and replaced by another filesystem engine underneath it.
            if let Some(mount) = mounts.mounts.iter().find(|m| m.dataset_id == *source_id.as_bytes()) {
                if mount.session.request_loop_stopped() || !mount.unmount.is_visible_for_report() {
                    return filesystem_snapshot_unmounted(source);
                }
                return if request.command == LivePoolAdminCommand::SnapshotRollback {
                    mount.dataset_replacement.rollback_snapshot(request)
                } else {
                    dispatch_to_filesystem_engine(&mount.engine, request)
                };
            }
            if primary_id == *source_id.as_bytes() {
                if !mounts.primary_mount.as_ref().is_some_and(FuseExportUnmount::is_visible_for_report) {
                    return filesystem_snapshot_unmounted(source);
                }
                return primary_snapshot_mutation(request, admin);
            }
        }
        if requires_mounted_filesystem {
            return filesystem_snapshot_unmounted(source);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (completion, shutdown);
    let source_kind = match snapshot_source_kind(source, admin) {
        Ok(source_kind) => source_kind,
        Err(response) => return response,
    };
    match source_kind {
        SnapshotSourceKind::MountedFilesystem => primary_snapshot_mutation(request, admin),
        SnapshotSourceKind::Volume if requires_mounted_filesystem => filesystem_snapshot_unmounted(source),
        SnapshotSourceKind::Volume if hold => LivePoolAdminResponse::error(1, "qualified snapshot holds require a mounted filesystem"),
        SnapshotSourceKind::Volume => {
            #[cfg(feature = "block-volume")]
            {
                let targets = match volume_mutation_targets(request) {
                    Ok(targets) => targets,
                    Err(error) => return live_admin_typed_error(error),
                };
                if request.command == LivePoolAdminCommand::SnapshotRollback {
                    return rollback_live_volume(request, admin, shutdown, block_export, &targets);
                }
                match with_volume_mutation_admission(block_export, &targets, || {
                    delegate_admin_request(request, admin)
                }) {
                    Ok(response) => response,
                    Err(message) => {
                        let (command, operation) = request.command.parts();
                        LivePoolAdminResponse::error(
                            1,
                            format!("{command} {operation} refused: {message}"),
                        )
                    }
                }
            }
            #[cfg(not(feature = "block-volume"))]
            {
                delegate_admin_request(request, admin)
            }
        }
    }
}

#[cfg(feature = "block-volume")]
fn rollback_live_volume(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    block_export: &SharedBlockExport,
    targets: &[&str],
) -> LivePoolAdminResponse {
    let target = match required_request_arg_str(&request.args, "target") {
        Ok(target) => target,
        Err(error) => return live_admin_typed_error(error),
    };
    let result = publish_after_volume_check(
        admin, shutdown, block_export, targets,
        |runtime| runtime.begin_live_volume_rollback(target),
        |runtime, check| check.step(runtime),
        |owner, check| owner.select_checked_volume_snapshot_dataset(target, check),
        |runtime, check| runtime.select_live_volume_rollback(target, check),
    );
    volume_rollback_response(request, result)
}

#[cfg(feature = "block-volume")]
fn clone_live_volume(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    block_export: &SharedBlockExport,
    targets: &[&str],
) -> LivePoolAdminResponse {
    let (clone, source) = match (
        required_request_arg_str(&request.args, "clone"),
        required_request_arg_str(&request.args, "source"),
    ) {
        (Ok(clone), Ok(source)) => (clone, source),
        (Err(error), _) | (_, Err(error)) => return live_admin_typed_error(error),
    };
    let result = publish_after_volume_check(
        admin, shutdown, block_export, targets,
        |runtime| runtime.begin_live_volume_clone(clone, source),
        |runtime, check| check.step(runtime),
        |owner, check| owner.select_checked_volume_clone_dataset(clone, source, check),
        |runtime, check| runtime.select_live_volume_clone(clone, source, check),
    );
    volume_clone_creation_response(request, result)
}

#[cfg(feature = "block-volume")]
fn publish_after_volume_check<C, T>(
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    block_export: &SharedBlockExport,
    targets: &[&str],
    begin: impl FnOnce(&tidefs_pool_runtime::PoolRuntime) -> tidefs_pool_runtime::Result<C>,
    step: impl Fn(&tidefs_pool_runtime::PoolRuntime, &mut C) -> tidefs_pool_runtime::Result<bool>,
    select_mounted: impl FnOnce(&mut tidefs_local_filesystem::PoolDatasetOwner, C) -> tidefs_local_filesystem::Result<T>,
    select_standalone: impl FnOnce(&mut tidefs_pool_runtime::PoolRuntime, C) -> tidefs_pool_runtime::Result<T>,
) -> Result<T, String> {
    let mut check = with_volume_mutation_admission(block_export, targets, || {
        volume_scrub_turn(admin, shutdown, begin)
    })??;
    // Release both locks between scrub turns. A newly active export must
    // still prevent the final mutation.
    while !volume_scrub_turn(admin, shutdown, |runtime| step(runtime, &mut check))? {
        thread::yield_now();
    }
    with_volume_mutation_admission(block_export, targets, || match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => {
            let mut owner = pool_owner.borrow_mut();
            if shutdown.load(Ordering::Acquire) {
                return Err("Pool owner is shutting down".to_string());
            }
            select_mounted(&mut owner, check).map_err(|error| error.to_string())
        }
        LiveOwnerAdmin::StandaloneBlock { runtime } => {
            let mut runtime = runtime.lock().map_err(|_| "shared Pool runtime lock poisoned".to_string())?;
            if shutdown.load(Ordering::Acquire) {
                return Err("Pool owner is shutting down".to_string());
            }
            select_standalone(&mut runtime, check).map_err(|error| error.to_string())
        }
    })?
}

#[cfg(feature = "block-volume")]
fn volume_rollback_response(
    request: &LivePoolAdminRequest,
    result: Result<tidefs_pool_runtime::VolumeSnapshotRestoreResult, String>,
) -> LivePoolAdminResponse {
    let units = request.byte_units;
    match result {
        Ok(result) if request.output.wants_json() => LivePoolAdminResponse::ok_machine_json(
            json!({
                "ok": true,
                "outcome": "restored",
                "snapshot": tidefs_local_filesystem::volume_snapshot_json(&result.snapshot),
                "size": result.geometry.capacity_bytes,
                "generation": result.generation,
                "resize_generation": result.resize_generation,
                "snapshot_generation": result.snapshot_generation,
            })
            .to_string(),
        ),
        Ok(result) => LivePoolAdminResponse::ok_text(format!(
            "volume snapshot '{}' restored to '{}' (size={} generation={} resize_generation={} snapshot_generation={})",
            result.snapshot.path,
            result.snapshot.source_path,
            units.display(result.geometry.capacity_bytes),
            result.generation,
            result.resize_generation,
            result.snapshot_generation,
        )),
        Err(error) => {
            LivePoolAdminResponse::error(1, format!("snapshot rollback: {error}"))
        }
    }
}

fn snapshot_source_kind(
    source: &str,
    admin: &LiveOwnerAdmin,
) -> Result<SnapshotSourceKind, LivePoolAdminResponse> {
    match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => {
            let owner = pool_owner.borrow();
            snapshot_catalog_source_kind(
                owner.dataset_catalog(),
                Some(owner.mounted_dataset_id()),
                source,
            )
        }
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { runtime } => {
            let runtime = runtime.lock().map_err(|_| {
                LivePoolAdminResponse::error(1, "shared Pool runtime lock poisoned")
            })?;
            snapshot_catalog_source_kind(runtime.dataset_catalog(), None, source)
        }
    }
}

fn snapshot_catalog_source_kind(
    catalog: &DatasetCatalog,
    mounted_dataset_id: Option<[u8; 16]>,
    source: &str,
) -> Result<SnapshotSourceKind, LivePoolAdminResponse> {
    let dataset_id = catalog.lookup(source).map_err(|_| {
        LivePoolAdminResponse::error(
            1,
            format!("snapshot source '{source}' does not exist in the canonical Pool catalog"),
        )
    })?;
    let (_, _, source_type, _, _, _) = catalog.get_by_id(&dataset_id).ok_or_else(|| {
        LivePoolAdminResponse::error(
            1,
            format!("snapshot source '{source}' lost its catalog identity"),
        )
    })?;
    match source_type {
        DatasetType::Volume => Ok(SnapshotSourceKind::Volume),
        DatasetType::Filesystem
            if mounted_dataset_id.is_some_and(|mounted| mounted == *dataset_id.as_bytes()) =>
        {
            Ok(SnapshotSourceKind::MountedFilesystem)
        }
        DatasetType::Filesystem => Err(filesystem_snapshot_unmounted(source)),
        DatasetType::Snapshot => Err(LivePoolAdminResponse::error(
            1,
            format!("snapshot source '{source}' is itself a snapshot, not a filesystem or volume"),
        )),
    }
}

#[cfg(feature = "block-volume")]
fn volume_lifecycle_mutation(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
    shutdown: &AtomicBool,
    block_export: &SharedBlockExport,
) -> LivePoolAdminResponse {
    let targets = match volume_mutation_targets(request) {
        Ok(targets) => targets,
        Err(error) => return live_admin_typed_error(error),
    };
    if request.command == LivePoolAdminCommand::SnapshotCloneCreate {
        return clone_live_volume(request, admin, shutdown, block_export, &targets);
    }
    match with_volume_mutation_admission(block_export, &targets, || {
        delegate_admin_request(request, admin)
    }) {
        Ok(response) => response,
        Err(message) => {
            let (command, operation) = request.command.parts();
            LivePoolAdminResponse::error(1, format!("{command} {operation} refused: {message}"))
        }
    }
}

#[cfg(feature = "block-volume")]
fn with_volume_mutation_admission<T>(
    block_export: &SharedBlockExport,
    targets: &[&str],
    mutation: impl FnOnce() -> T,
) -> Result<T, String> {
    let export_admission = block_export
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for target in targets {
        ensure_volume_mutation_allowed(&export_admission.active, target)?;
    }
    let result = mutation();
    drop(export_admission);
    Ok(result)
}

#[cfg(feature = "block-volume")]
fn ensure_volume_mutation_allowed(
    active: &BTreeMap<String, BlockAttachment>,
    target: &str,
) -> Result<(), String> {
    if active.contains_key(target) {
        return Err(format!(
            "volume '{target}' is actively exported by this live owner; close the block export before mutation"
        ));
    }
    Ok(())
}

#[cfg(feature = "block-volume")]
fn volume_mutation_targets(
    request: &LivePoolAdminRequest,
) -> Result<Vec<&str>, LivePoolAdminError> {
    if request.command == LivePoolAdminCommand::SnapshotCloneCreate {
        let clone = required_request_arg_str(&request.args, "clone")?;
        let source = required_request_arg_str(&request.args, "source")?;
        let source_volume = volume_snapshot_source(source)?;
        return Ok(vec![source_volume, clone]);
    }
    if matches!(
        request.command,
        LivePoolAdminCommand::SnapshotCloneDelete | LivePoolAdminCommand::SnapshotClonePromote
    ) {
        return Ok(vec![required_request_arg_str(&request.args, "clone")?]);
    }
    let name = match request.command {
        LivePoolAdminCommand::DatasetResize | LivePoolAdminCommand::DatasetDestroy => "name",
        LivePoolAdminCommand::DatasetRename => "old_name",
        LivePoolAdminCommand::SnapshotCreate
        | LivePoolAdminCommand::SnapshotDestroy
        | LivePoolAdminCommand::SnapshotRollback => "target",
        _ => {
            return Err(LivePoolAdminError::malformed(
                "live-owner volume mutation has no target",
            ))
        }
    };
    let target = request_arg_str(&request.args, name)?;
    let target = target
        .ok_or_else(|| LivePoolAdminError::malformed(format!("object mutation requires {name}")))?;
    if matches!(
        request.command,
        LivePoolAdminCommand::SnapshotCreate
            | LivePoolAdminCommand::SnapshotDestroy
            | LivePoolAdminCommand::SnapshotRollback
    ) {
        return Ok(vec![canonical_snapshot_source(target)?]);
    }
    Ok(vec![target])
}

fn canonical_snapshot_source(target: &str) -> Result<&str, LivePoolAdminError> {
    let (source, snapshot) = target.rsplit_once('@').ok_or_else(|| {
        LivePoolAdminError::malformed("snapshot target requires <filesystem-or-volume>@<snapshot>")
    })?;
    if source.is_empty() || snapshot.is_empty() || snapshot.contains('/') {
        return Err(LivePoolAdminError::malformed(
            "snapshot target must name one source and one snapshot",
        ));
    }
    Ok(source)
}

#[cfg(feature = "block-volume")]
fn volume_snapshot_source(target: &str) -> Result<&str, LivePoolAdminError> {
    let (source, snapshot) = target.rsplit_once('@').ok_or_else(|| {
        LivePoolAdminError::malformed("volume snapshot target requires <volume>@<snapshot>")
    })?;
    if source.is_empty() || snapshot.is_empty() || source.contains('@') {
        return Err(LivePoolAdminError::malformed(
            "volume snapshot target must name one source and one snapshot",
        ));
    }
    Ok(source)
}

#[cfg(feature = "block-volume")]
fn stop_active_block_exports(block_export: &SharedBlockExport) {
    let mut state = block_export.state.lock().unwrap_or_else(|p| p.into_inner());
    state.closing = true;
    for attachment in state.active.values() {
        attachment.shutdown.store(true, Ordering::Release);
        if let Some(waker) = &attachment.close_waker {
            waker.notify();
        }
    }
}

/// Keep attachment admission locked across the kernel's normal-stop
/// decision. A busy refusal changes neither the admission nor other disks.
#[cfg(feature = "block-volume")]
fn shutdown_with_block_admission_closed<T>(
    block_export: &SharedBlockExport,
    request_shutdown: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let mut state = block_export
        .state
        .lock()
        .map_err(|_| "active block export lock poisoned")?;
    if let Some(volume) = state.active.keys().find(|volume| Some(volume.as_str()) != block_export.original.as_deref()) {
        return Err(format!(
            "block attachment '{volume}' is busy; close its block users and run 'tidefsctl volume detach <pool>/{volume}' before exporting"
        ));
    }
    require_original_serving(block_export, &state)?;
    let result = request_shutdown()?;
    state.closing = true;
    Ok(result)
}

#[cfg(feature = "block-volume")]
fn require_original_serving(exports: &BlockExportState, activity: &BlockExportActivity) -> Result<(), String> {
    if exports.original.as_ref().is_some_and(|name| {
        activity.active.get(name).is_some_and(|original| original.device.is_none())
    }) {
        return Err("original standalone ublk disk is still starting".to_string());
    }
    Ok(())
}

#[cfg(feature = "block-volume")]
fn note_block_export_serving(exports: &BlockExportState, volume: &str, ticket: &Arc<AtomicBool>, device: u32) {
    let mut state = exports.state.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(attachment) = state.active.get_mut(volume).filter(|attachment| Arc::ptr_eq(&attachment.shutdown, ticket)) {
        attachment.device = Some(device);
    }
}

#[cfg(feature = "block-volume")]
fn reserve_block_export(
    block_export: &SharedBlockExport,
    owner_shutdown: &Arc<AtomicBool>,
    pool: &str,
    volume: &str,
    export_shutdown: &Arc<AtomicBool>,
    stop: std::sync::mpsc::Sender<StandaloneExportRequest>,
    close_waker: Option<QueueWaker>,
) -> Result<(), String> {
    let mut state = block_export
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.closing || owner_shutdown.load(Ordering::Acquire) {
        return Err("live owner is shutting down".to_string());
    }
    if state.active.contains_key(volume) {
        return Err(format!("pool '{pool}' already exports volume '{volume}'"));
    }
    require_original_serving(block_export, &state)?;
    state.active.insert(volume.to_owned(), BlockAttachment {
        shutdown: Arc::clone(export_shutdown), device: None, stop: Some(stop), close_waker, detached: None,
    });
    Ok(())
}

#[cfg(feature = "block-volume")]
fn clear_block_export(
    block_export: &SharedBlockExport,
    volume: &str,
    export_shutdown: &Arc<AtomicBool>,
    completion: Option<Result<(), String>>,
) {
    let mut state = block_export
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state
        .active
        .get(volume)
        .is_some_and(|current| Arc::ptr_eq(&current.shutdown, export_shutdown))
    {
        let attachment = state.active.remove(volume).expect("matching block attachment");
        if let Some(waiter) = attachment.detached {
            let response = completion.clone().unwrap_or_else(|| Err("block carrier stopped before completing detach".into()));
            let _ = waiter.send(response);
        }
        if let Some(Err(error)) = completion {
            state.first_error.get_or_insert(error);
        }
        if state.active.is_empty() {
            block_export.idle.notify_all();
        }
    }
}

#[cfg(feature = "block-volume")]
fn wait_for_block_export_stop(block_export: &SharedBlockExport) -> Result<(), String> {
    let mut state = block_export
        .state
        .lock()
        .map_err(|_| "active block export lock poisoned".to_string())?;
    while !state.active.is_empty() {
        state = block_export
            .idle
            .wait(state)
            .map_err(|_| "active block export wait lock poisoned".to_string())?;
    }
    state.first_error.take().map_or(Ok(()), Err)
}

#[cfg(feature = "block-volume")]
fn detach_volume(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    exports: &BlockExportState,
) -> LivePoolAdminResponse {
    if let Err(error) = validate_request_arg_names(&request.args, &["volume"]) {
        return live_admin_typed_error(error);
    }
    let volume = match required_request_arg_str(&request.args, "volume") {
        Ok(volume) => volume,
        Err(error) => return live_admin_typed_error(error),
    };
    if let Err(error) = stop_named_attachment(exports, volume) {
        return LivePoolAdminResponse::error(1, format!("volume detach {}/{volume}: {error}", manifest.pool_name));
    }
    LivePoolAdminResponse::ok_text(format!("Detached {}/{volume}", manifest.pool_name))
}

#[cfg(feature = "block-volume")]
fn stop_named_attachment(exports: &BlockExportState, volume: &str) -> Result<(), String> {
    use std::sync::mpsc::channel;

    let (stop, stopped) = channel();
    let (done, detached) = channel();
    let ticket = {
        let mut state = exports.state.lock().map_err(|_| "active block export lock poisoned")?;
        if state.closing {
            return Err("live owner is shutting down".into());
        }
        let attachment = state.active.get_mut(volume).ok_or("volume is not attached")?;
        let carrier = attachment.stop.as_ref().ok_or("the original standalone volume owns this pool; export the pool instead")?;
        if attachment.device.is_none() {
            return Err("volume is still starting".into());
        }
        if attachment.detached.is_some() {
            return Err("volume detach is already in progress".into());
        }
        carrier.send(stop).map_err(|_| "block queue stopped before deciding detach")?;
        attachment.detached = Some(done);
        if let Some(waker) = &attachment.close_waker {
            waker.notify();
        }
        attachment.shutdown.clone()
    };
    match stopped.recv() {
        Ok(Ok(())) => detached.recv().map_err(|_| "block carrier did not report close".to_string())?,
        Err(_) => detached.recv().map_err(|_| "block queue stopped before deciding detach".to_string())?,
        Ok(Err(error)) => {
            // A safe-stop refusal doesn't change the attachment or its siblings.
            let mut state = exports.state.lock().map_err(|_| "active block export lock poisoned")?;
            if let Some(attachment) = state.active.get_mut(volume).filter(|entry| Arc::ptr_eq(&entry.shutdown, &ticket)) {
                attachment.detached = None;
            }
            Err(error.to_string())
        }
    }
}

#[cfg(feature = "block-volume")]
fn block_attach(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    block_export: &SharedBlockExport,
    attach_stream: Option<&UnixStream>,
    owner_shutdown: &Arc<AtomicBool>,
) -> LivePoolAdminResponse {
    let (volume, nr_hw_queues, queue_depth, drain_deadline_secs) =
        match block_attach_request_args(&request.args) {
            Ok(args) => args,
            Err(err) => return live_admin_typed_error(err),
        };
    if let Err(error) = validate_named_export_queues(nr_hw_queues, queue_depth) {
        return live_admin_typed_error(LivePoolAdminError::malformed(error.to_string()));
    }
    if owner_shutdown.load(Ordering::Acquire) {
        return LivePoolAdminResponse::error(1, "live owner is shutting down");
    }

    // Local graceful stop must exclude openers. Clustered shutdown can
    // signal loss of authority and must not wait for block users.
    let shutdown_needs_safe_stop = match admin {
        LiveOwnerAdmin::Fuse { local_shutdown_needs_safe_stop, .. } => *local_shutdown_needs_safe_stop,
        LiveOwnerAdmin::StandaloneBlock { .. } => true,
    };
    if shutdown_needs_safe_stop {
        // A host refusal is not a failed close: check before registering
        // an attachment that can contribute to the Pool's shutdown result.
        if let Err(error) = check_attached_export_host() {
            return LivePoolAdminResponse::error(1, format!("block attach for {}/{}: {error}", manifest.pool_name, volume));
        }
    }

    let export_shutdown = Arc::new(AtomicBool::new(false));
    let (stop, stop_requests) = std::sync::mpsc::channel();
    let close_waker = QueueWaker::new().ok();
    if let Err(message) = reserve_block_export(
        block_export,
        owner_shutdown,
        &manifest.pool_name,
        volume,
        &export_shutdown,
        stop,
        close_waker.clone(),
    ) {
        return LivePoolAdminResponse::error(1, message);
    }
    let open = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } =>
            PoolVolumeBackend::open_mounted(pool_owner.clone(), volume, manifest.read_only),
        LiveOwnerAdmin::StandaloneBlock { runtime } =>
            PoolVolumeBackend::open_shared(runtime.clone(), volume, manifest.read_only),
    };
    let mut backend = match open {
        Ok(backend) => backend,
        Err(err) => {
            clear_block_export(block_export, volume, &export_shutdown, None);
            return LivePoolAdminResponse::error(
                1,
                format!("open Pool volume '{volume}' for block export: {err}"),
            );
        }
    };
    if export_shutdown.load(Ordering::Acquire) || owner_shutdown.load(Ordering::Acquire) {
        drop(backend);
        clear_block_export(block_export, volume, &export_shutdown, None);
        return LivePoolAdminResponse::error(1, "live owner is shutting down");
    }

    // Losing the attach process requests a kernel safe stop, not the
    // Pool owner's shutdown. A busy disk must keep serving its openers.
    let client_disconnected = Arc::new(AtomicBool::new(false));
    let disconnect_stop = Arc::new(AtomicBool::new(false));
    let disconnect_join = attach_stream.and_then(|stream| {
        let reader = stream.try_clone().ok()?;
        let monitor = monitor_client_disconnect(
            reader,
            Arc::clone(&disconnect_stop),
            Arc::clone(&client_disconnected),
            close_waker.clone(),
        );
        Some((stream, monitor))
    });

    let result = run_attached_ublk_device(
        &mut backend,
        Arc::clone(&export_shutdown),
        stop_requests,
        client_disconnected,
        close_waker.as_ref(),
        shutdown_needs_safe_stop,
        nr_hw_queues,
        queue_depth,
        drain_deadline_secs,
        &mut |device| note_block_export_serving(block_export, volume, &export_shutdown, device),
    );
    // Release the dataset pin before notifying a waiter or admitting a replacement.
    drop(backend);
    if let Some((stream, monitor)) = disconnect_join {
        stop_client_disconnect_monitor(stream, &disconnect_stop, monitor);
    }
    let (completion, response) = match result {
        Ok(_) => (Some(Ok(())), LivePoolAdminResponse::ok_text(format!(
            "block export stopped: {}/{}",
            manifest.pool_name, volume
        ))),
        Err(NamedUblkError::StartupRefused(error)) => (None, LivePoolAdminResponse::error(
            1, format!("block attach for {}/{}: {error}", manifest.pool_name, volume),
        )),
        Err(NamedUblkError::Carrier(error)) => {
            let message = format!("block export failed for {}/{}: {error}", manifest.pool_name, volume);
            (Some(Err(message.clone())), LivePoolAdminResponse::error(1, message))
        }
    };
    clear_block_export(block_export, volume, &export_shutdown, completion);
    response
}

#[cfg(feature = "block-volume")]
fn monitor_client_disconnect(
    mut stream: UnixStream,
    stop: Arc<AtomicBool>,
    client_disconnected: Arc<AtomicBool>,
    close_waker: Option<QueueWaker>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut byte = [0_u8; 1];
        while !stop.load(Ordering::Acquire) {
            let observed = stream.read(&mut byte);
            if stop.load(Ordering::Acquire) {
                break;
            }
            if !matches!(observed, Err(error) if matches!(error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
            {
                client_disconnected.store(true, Ordering::Release);
                if let Some(waker) = &close_waker {
                    waker.notify();
                }
                break;
            }
        }
    })
}

#[cfg(feature = "block-volume")]
fn stop_client_disconnect_monitor(stream: &UnixStream, stop: &AtomicBool, join: JoinHandle<()>) {
    // The carrier is already closed. Wake only the read half of the same
    // socket; the accepted attach client still owns its terminal reply.
    stop.store(true, Ordering::Release);
    let _ = stream.shutdown(std::net::Shutdown::Read);
    // The read timeout still bounds the join if shutdown fails.
    let _ = join.join();
}

#[cfg(feature = "block-volume")]
fn block_attach_request_args(
    args: &LivePoolAdminArgs,
) -> Result<(&str, u16, u16, u64), LivePoolAdminError> {
    validate_request_arg_names(
        args,
        &[
            "volume",
            "nr_hw_queues",
            "queue_depth",
            "drain_deadline_secs",
        ],
    )?;
    let volume = request_arg_str(args, "volume")?
        .ok_or_else(|| LivePoolAdminError::malformed("block attach requires volume"))?;
    let nr_hw_queues = request_arg_u16(args, "nr_hw_queues")?.unwrap_or(1);
    let queue_depth = request_arg_u16(args, "queue_depth")?.unwrap_or(64);
    let drain_deadline_secs = request_arg_u64(args, "drain_deadline_secs")?.unwrap_or(30);
    validate_ublk_drain_deadline(drain_deadline_secs)
        .map_err(|error| LivePoolAdminError::malformed(error.to_string()))?;
    Ok((volume, nr_hw_queues, queue_depth, drain_deadline_secs))
}

fn validate_request_pool_identity(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
) -> Result<(), LivePoolAdminResponse> {
    if request.pool != manifest.pool_name {
        return Err(live_admin_malformed(format!(
            "live owner for pool '{}' cannot serve pool '{}'",
            manifest.pool_name, request.pool
        )));
    }
    let requires_uuid = matches!(
        request.command,
        LivePoolAdminCommand::DatasetDefrag
            | LivePoolAdminCommand::SnapshotScrub
            | LivePoolAdminCommand::SnapshotGet
            | LivePoolAdminCommand::SnapshotPruneScheduled
            | LivePoolAdminCommand::VolumeAttach
            | LivePoolAdminCommand::VolumeDetach
            | LivePoolAdminCommand::VolumeScrub
    ) || request.output == LivePoolAdminOutput::SnapshotSpool;
    if requires_uuid && request.pool_uuid.is_none() {
        let (command, operation) = request.command.parts();
        return Err(live_admin_malformed(format!(
            "{command} {operation} requires an exact pool UUID"
        )));
    }
    if let Err(message) = validate_requested_pool_uuid(request.pool_uuid.as_deref(), manifest) {
        return Err(live_admin_malformed(message));
    }
    Ok(())
}

fn validate_requested_pool_uuid(
    requested_uuid: Option<&str>,
    manifest: &LiveOwnerManifest,
) -> Result<(), String> {
    let Some(requested_uuid) = requested_uuid else {
        return Ok(());
    };
    if requested_uuid.eq_ignore_ascii_case(&manifest.pool_uuid) {
        return Ok(());
    }
    Err(format!(
        "live owner for pool '{}' owns uuid {}, not requested uuid {}",
        manifest.pool_name, manifest.pool_uuid, requested_uuid
    ))
}

fn delegate_admin_request(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
) -> LivePoolAdminResponse {
    match admin {
        LiveOwnerAdmin::Fuse { engine, .. } => dispatch_to_filesystem_engine(engine, request),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { runtime } => {
            standalone_block_admin_request(request, runtime)
        }
    }
}

fn dispatch_to_filesystem_engine(
    engine: &LiveOwnerEngine,
    request: &LivePoolAdminRequest,
) -> LivePoolAdminResponse {
    match engine.lock() {
        Ok(engine) => match engine.live_pool_admin_request(request) {
            Ok(response) => response,
            Err(_) => unsupported_admin_command_response(request),
        },
        Err(_) => LivePoolAdminResponse::error(1, "live owner engine lock poisoned"),
    }
}

fn filesystem_snapshot_unmounted(source: &str) -> LivePoolAdminResponse {
    LivePoolAdminResponse::error(
        1,
        format!("filesystem snapshot source '{source}' is not mounted by this live owner"),
    )
}

fn primary_snapshot_mutation(
    request: &LivePoolAdminRequest,
    admin: &LiveOwnerAdmin,
) -> LivePoolAdminResponse {
    if request.command != LivePoolAdminCommand::SnapshotRollback {
        return delegate_admin_request(request, admin);
    }
    match admin {
        LiveOwnerAdmin::Fuse {
            dataset_replacement,
            ..
        } => dataset_replacement.rollback_snapshot(request),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { runtime } => {
            standalone_block_admin_request(request, runtime)
        }
    }
}

#[cfg(feature = "block-volume")]
fn standalone_block_admin_request(
    request: &LivePoolAdminRequest,
    runtime: &SharedPoolRuntime,
) -> LivePoolAdminResponse {
    let mut runtime = match runtime.lock() {
        Ok(runtime) => runtime,
        Err(_) => return LivePoolAdminResponse::error(1, "shared Pool runtime lock poisoned"),
    };
    if runtime.pool().is_read_only()
        && matches!(
            request.command,
            LivePoolAdminCommand::DatasetResize
                | LivePoolAdminCommand::DatasetRename
                | LivePoolAdminCommand::DatasetDestroy
                | LivePoolAdminCommand::SnapshotCreate
                | LivePoolAdminCommand::SnapshotDestroy
                | LivePoolAdminCommand::SnapshotRollback
                | LivePoolAdminCommand::SnapshotCloneCreate
                | LivePoolAdminCommand::SnapshotCloneDelete
                | LivePoolAdminCommand::SnapshotClonePromote
        )
    {
        return LivePoolAdminResponse::error(1, "standalone block owner is read-only");
    }
    let wants_json = request.output.wants_json();
    let units = request.byte_units;
    if matches!(
        request.command,
        LivePoolAdminCommand::DatasetResize
            | LivePoolAdminCommand::DatasetRename
            | LivePoolAdminCommand::DatasetDestroy
    ) {
        let requested_type = match required_request_arg_str(&request.args, "type") {
            Ok(requested_type) => requested_type,
            Err(error) => return live_admin_typed_error(error),
        };
        if requested_type != "volume" {
            return LivePoolAdminResponse::error(
                1,
                format!("standalone block owner serves volumes, not {requested_type} objects"),
            );
        }
        let name_key = if request.command == LivePoolAdminCommand::DatasetRename {
            "old_name"
        } else {
            "name"
        };
        let name = match required_request_arg_str(&request.args, name_key) {
            Ok(name) => name,
            Err(error) => return live_admin_typed_error(error),
        };
        let dataset_id = match runtime.dataset_catalog().lookup(name) {
            Ok(dataset_id) => dataset_id,
            Err(_) => {
                return LivePoolAdminResponse::error(1, format!("volume '{name}' does not exist"))
            }
        };
        let Some((_, _, actual, _, _, _)) = runtime.dataset_catalog().get_by_id(&dataset_id) else {
            return LivePoolAdminResponse::error(
                1,
                format!("volume '{name}' lost its catalog identity"),
            );
        };
        if actual != tidefs_dataset_lifecycle::DatasetType::Volume {
            return LivePoolAdminResponse::error(
                1,
                format!("'{name}' is a {actual}, not a volume"),
            );
        }
    }
    if matches!(
        request.command,
        LivePoolAdminCommand::SnapshotCreate
            | LivePoolAdminCommand::SnapshotDestroy
            | LivePoolAdminCommand::SnapshotRollback
    ) {
        let target = match required_request_arg_str(&request.args, "target") {
            Ok(target) => target,
            Err(error) => return live_admin_typed_error(error),
        };
        let source = match canonical_snapshot_source(target) {
            Ok(source) => source,
            Err(error) => return live_admin_typed_error(error),
        };
        match snapshot_catalog_source_kind(runtime.dataset_catalog(), None, source) {
            Ok(SnapshotSourceKind::Volume) => {}
            Ok(SnapshotSourceKind::MountedFilesystem) => unreachable!(),
            Err(response) => return response,
        }
    }
    match request.command {
        LivePoolAdminCommand::PoolGet | LivePoolAdminCommand::PoolListProps => {
            use tidefs_local_filesystem::operator_properties::pool_properties;
            if request.command == LivePoolAdminCommand::PoolListProps {
                let family = match request_arg_str(&request.args, "family") {
                    Ok(family) => family,
                    Err(error) => return live_admin_typed_error(error),
                };
                return pool_properties(&runtime, "all", true, std::iter::empty()).list("pool list-props", family, units);
            }
            let property = match required_request_arg_str(&request.args, "property") {
                Ok(property) => property,
                Err(error) => return live_admin_typed_error(error),
            };
            let pool = runtime.pool();
            pool_properties(&runtime, property, true, std::iter::empty()).render_pool(
                &pool.config().name, pool.pool_guid(), property, wants_json, units,
            )
        }
        LivePoolAdminCommand::DatasetGet | LivePoolAdminCommand::DatasetListProps => {
            let (path, kind) = match (
                required_request_arg_str(&request.args, "name"),
                required_request_arg_str(&request.args, "type"),
            ) {
                (Ok(path), Ok(kind)) => (path, kind),
                (Err(error), _) | (_, Err(error)) => return live_admin_typed_error(error),
            };
            if kind != "volume" {
                return LivePoolAdminResponse::error(1, format!("standalone block owner serves volumes, not {kind} objects"));
            }
            let listing = request.command == LivePoolAdminCommand::DatasetListProps;
            let selector = if listing { "all" } else {
                match required_request_arg_str(&request.args, "property") {
                    Ok(property) => property,
                    Err(error) => return live_admin_typed_error(error),
                }
            };
            let rows = match tidefs_local_filesystem::operator_properties::volume_properties(&runtime, path, selector, true) {
                Ok(rows) => rows,
                Err(error) => return LivePoolAdminResponse::error(1, error),
            };
            if listing {
                let family = match request_arg_str(&request.args, "family") {
                    Ok(family) => family,
                    Err(error) => return live_admin_typed_error(error),
                };
                rows.list("volume list-props", family, units)
            } else {
                rows.render_live_dataset(runtime.pool(), path, kind, selector, wants_json, units)
            }
        }

        LivePoolAdminCommand::SnapshotGet => {
            let (target, property) = match (
                required_request_arg_str(&request.args, "target"),
                required_request_arg_str(&request.args, "property"),
            ) {
                (Ok(target), Ok(property)) => (target, property),
                (Err(error), _) | (_, Err(error)) => return live_admin_typed_error(error),
            };
            tidefs_local_filesystem::operator_properties::snapshot_report(&runtime, request, target, property)
        }
        LivePoolAdminCommand::DeviceGet => {
            let (member, property) = match (
                required_request_arg_str(&request.args, "member"),
                required_request_arg_str(&request.args, "property"),
            ) {
                (Ok(member), Ok(property)) => (member, property),
                (Err(error), _) | (_, Err(error)) => return live_admin_typed_error(error),
            };
            tidefs_local_filesystem::operator_properties::device_report(&runtime, request, member, property)
        }

        LivePoolAdminCommand::DatasetResize => {
            let name = match required_request_arg_str(&request.args, "name") {
                Ok(name) => name,
                Err(error) => return live_admin_typed_error(error),
            };
            let size = match request_arg_u64(&request.args, "size") {
                Ok(Some(size)) => size,
                Ok(None) => {
                    return live_admin_malformed("volume resize requires size");
                }
                Err(error) => return live_admin_typed_error(error),
            };
            match runtime.resize_volume(name, size) {
                Ok(result) if wants_json => LivePoolAdminResponse::ok_machine_json(
                    json!({
                        "ok": true,
                        "operation": "resize",
                        "pool": runtime.pool().config().name,
                        "pool_name": runtime.pool().config().name,
                        "pool_uuid": hex_uuid(&runtime.pool().pool_guid()),
                        "name": name,
                        "type": "volume",
                        "size": result.geometry.capacity_bytes,
                        "block_size": result.geometry.block_size_bytes,
                        "generation": result.generation,
                        "resize_generation": result.resize_generation,
                    })
                    .to_string(),
                ),
                Ok(result) => LivePoolAdminResponse::ok_text(format!(
                    "volume '{name}' resized in imported pool '{}': size={} block_size={} generation={} resize_generation={}",
                    request.pool,
                    units.display(result.geometry.capacity_bytes),
                    units.display(u64::from(result.geometry.block_size_bytes)),
                    result.generation,
                    result.resize_generation,
                )),
                Err(error) => {
                    LivePoolAdminResponse::error(1, format!("volume resize: {error}"))
                }
            }
        }
        LivePoolAdminCommand::DatasetRename => {
            let old_name = match required_request_arg_str(&request.args, "old_name") {
                Ok(name) => name,
                Err(error) => return live_admin_typed_error(error),
            };
            let new_name = match required_request_arg_str(&request.args, "new_name") {
                Ok(name) => name,
                Err(error) => return live_admin_typed_error(error),
            };
            match runtime.rename_dataset(old_name, new_name) {
                Ok(_) => LivePoolAdminResponse::ok_text(format!(
                    "volume '{old_name}' renamed to '{new_name}' in imported pool '{}'",
                    request.pool
                )),
                Err(error) => LivePoolAdminResponse::error(
                    1,
                    format!(
                        "volume rename: failed to rename '{old_name}' -> '{new_name}': {error}"
                    ),
                ),
            }
        }
        LivePoolAdminCommand::DatasetDestroy => {
            let name = match required_request_arg_str(&request.args, "name") {
                Ok(name) => name,
                Err(error) => return live_admin_typed_error(error),
            };
            match runtime.destroy_volume(name) {
                Ok(result) if wants_json => LivePoolAdminResponse::ok_machine_json(
                    json!({
                        "ok": true,
                        "operation": "destroy",
                        "pool": runtime.pool().config().name,
                        "pool_name": runtime.pool().config().name,
                        "pool_uuid": hex_uuid(&runtime.pool().pool_guid()),
                        "name": name,
                        "type": "volume",
                        "id": result.dataset_id.to_string(),
                        "destroyed_entries": 1,
                        "reclaim": standalone_reclaim_json(
                            result.reclaim.candidate_objects,
                            result.reclaim.handed_off_objects,
                            result.reclaim.pending_objects,
                            result.reclaim.pending_plans,
                            result.reclaim.handoff_error.as_deref(),
                        ),
                    })
                    .to_string(),
                ),
                Ok(result) => LivePoolAdminResponse::ok_text(format!(
                    "volume '{name}' logically destroyed; {}",
                    standalone_reclaim_line(
                        result.reclaim.candidate_objects,
                        result.reclaim.handed_off_objects,
                        result.reclaim.pending_objects,
                        result.reclaim.pending_plans,
                        result.reclaim.handoff_error.as_deref(),
                    ),
                )),
                Err(error) => LivePoolAdminResponse::error(1, format!("volume destroy: {error}")),
            }
        }
        LivePoolAdminCommand::SnapshotCreate => standalone_volume_snapshot_response(
            "created",
            required_request_arg_str(&request.args, "target").and_then(|target| {
                runtime
                    .create_volume_snapshot(target)
                    .map_err(|error| LivePoolAdminError::malformed(error.to_string()))
            }),
            wants_json,
            units,
        ),
        LivePoolAdminCommand::SnapshotCloneCreate => {
            let clone = match required_request_arg_str(&request.args, "clone") {
                Ok(clone) => clone,
                Err(error) => return live_admin_typed_error(error),
            };
            let source = match required_request_arg_str(&request.args, "source") {
                Ok(source) => source,
                Err(error) => return live_admin_typed_error(error),
            };
            if let Err(error) = volume_snapshot_source(source) {
                return LivePoolAdminResponse::error(
                    1,
                    format!(
                        "snapshot clone create: source '{source}' is not a canonical volume snapshot; filesystem SnapshotRecord clones are metadata aliases, not independently writable clones, and are unsupported by the product clone command: {}",
                        error.message
                    ),
                );
            }
            volume_clone_creation_response(request, runtime.create_volume_clone(clone, source).map_err(|error| error.to_string()))
        }
        LivePoolAdminCommand::SnapshotCloneDelete => {
            let clone = match required_request_arg_str(&request.args, "clone") {
                Ok(clone) => clone,
                Err(error) => return live_admin_typed_error(error),
            };
            match runtime.destroy_volume_clone(clone) {
                Ok(result) => {
                    let summary = &result.clone;
                    let line = format!("volume clone '{}' source_snapshot='{}' source_volume='{}' kind=volume promoted={} generation={} size={} block_size={}", summary.path, summary.source_snapshot_path, summary.source_volume_path, summary.promoted, summary.generation, units.display(summary.geometry.capacity_bytes), units.display(u64::from(summary.geometry.block_size_bytes)));
                    let value = json!({"path": summary.path, "id": summary.clone_id.to_string(), "source_snapshot": summary.source_snapshot_path, "source_snapshot_id": summary.source_snapshot_id.to_string(), "source_volume": summary.source_volume_path, "source_volume_id": summary.source_volume_id.to_string(), "kind": "volume", "promoted": summary.promoted, "generation": summary.generation, "size": summary.geometry.capacity_bytes, "block_size": summary.geometry.block_size_bytes});
                    if wants_json {
                        LivePoolAdminResponse::ok_machine_json(
                            json!({
                                "ok": true,
                                "outcome": "logically destroyed",
                                "clone": value,
                                "reclaim": standalone_reclaim_json(
                                    result.reclaim.candidate_objects,
                                    result.reclaim.handed_off_objects,
                                    result.reclaim.pending_objects,
                                    result.reclaim.pending_plans,
                                    result.reclaim.handoff_error.as_deref(),
                                ),
                            })
                            .to_string(),
                        )
                    } else {
                        LivePoolAdminResponse::ok_text(format!(
                            "{line} logically destroyed\n{}",
                            standalone_reclaim_line(
                                result.reclaim.candidate_objects,
                                result.reclaim.handed_off_objects,
                                result.reclaim.pending_objects,
                                result.reclaim.pending_plans,
                                result.reclaim.handoff_error.as_deref(),
                            ),
                        ))
                    }
                }
                Err(error) => LivePoolAdminResponse::error(1, format!("snapshot clone: {error}")),
            }
        }
        LivePoolAdminCommand::SnapshotClonePromote => {
            let clone = match required_request_arg_str(&request.args, "clone") {
                Ok(clone) => clone,
                Err(error) => return live_admin_typed_error(error),
            };
            standalone_volume_clone_response(
                "promoted",
                runtime
                    .promote_volume_clone(clone)
                    .map_err(|error| error.to_string()),
                wants_json,
                |summary| {
                    (format!("volume clone '{}' source_snapshot='{}' source_volume='{}' kind=volume promoted={} generation={} size={} block_size={}", summary.path, summary.source_snapshot_path, summary.source_volume_path, summary.promoted, summary.generation, units.display(summary.geometry.capacity_bytes), units.display(u64::from(summary.geometry.block_size_bytes))), json!({"path": summary.path, "id": summary.clone_id.to_string(), "source_snapshot": summary.source_snapshot_path, "source_snapshot_id": summary.source_snapshot_id.to_string(), "source_volume": summary.source_volume_path, "source_volume_id": summary.source_volume_id.to_string(), "kind": "volume", "promoted": summary.promoted, "generation": summary.generation, "size": summary.geometry.capacity_bytes, "block_size": summary.geometry.block_size_bytes}))
                },
            )
        }
        LivePoolAdminCommand::SnapshotDestroy => {
            let target = match required_request_arg_str(&request.args, "target") {
                Ok(target) => target,
                Err(error) => return live_admin_typed_error(error),
            };
            match runtime.destroy_volume_snapshot(target) {
                Ok(result) if wants_json => LivePoolAdminResponse::ok_machine_json(
                    json!({
                        "ok": true,
                        "outcome": "logically destroyed",
                        "snapshot": tidefs_local_filesystem::volume_snapshot_json(&result.snapshot),
                        "reclaim": standalone_reclaim_json(
                            result.reclaim.candidate_objects,
                            result.reclaim.handed_off_objects,
                            result.reclaim.pending_objects,
                            result.reclaim.pending_plans,
                            result.reclaim.handoff_error.as_deref(),
                        ),
                    })
                    .to_string(),
                ),
                Ok(result) => LivePoolAdminResponse::ok_text(format!(
                    "{} logically destroyed\n{}",
                    standalone_volume_snapshot_line(&result.snapshot, units),
                    standalone_reclaim_line(
                        result.reclaim.candidate_objects,
                        result.reclaim.handed_off_objects,
                        result.reclaim.pending_objects,
                        result.reclaim.pending_plans,
                        result.reclaim.handoff_error.as_deref(),
                    ),
                )),
                Err(error) => LivePoolAdminResponse::error(1, format!("snapshot destroy: {error}")),
            }
        }
        LivePoolAdminCommand::SnapshotRollback => {
            let target = match required_request_arg_str(&request.args, "target") {
                Ok(target) => target,
                Err(error) => return live_admin_typed_error(error),
            };
            volume_rollback_response(request, runtime.restore_volume_snapshot(target).map_err(|error| error.to_string()))
        }
        LivePoolAdminCommand::SnapshotList => match runtime.list_volume_snapshots() {
            Ok(snapshots) if wants_json => LivePoolAdminResponse::ok_machine_json(
                tidefs_local_filesystem::snapshot_inventory_json(
                    &runtime.pool().config().name, runtime.pool().pool_guid(), &[], &snapshots,
                ).to_string(),
            ),
            Ok(snapshots) if snapshots.is_empty() => LivePoolAdminResponse::ok_text("no snapshots"),
            Ok(snapshots) => LivePoolAdminResponse::ok_text(
                snapshots
                    .iter()
                    .map(|summary| standalone_volume_snapshot_line(summary, units))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(error) => LivePoolAdminResponse::error(1, format!("snapshot list: {error}")),
        },
        _ => unsupported_admin_command_response(request),
    }
}

fn required_request_arg_str<'a>(
    args: &'a LivePoolAdminArgs,
    name: &str,
) -> Result<&'a str, LivePoolAdminError> {
    request_arg_str(args, name)?
        .ok_or_else(|| LivePoolAdminError::malformed(format!("request requires {name}")))
}

#[cfg(feature = "block-volume")]
fn standalone_volume_snapshot_response(
    outcome: &str,
    result: Result<PoolVolumeSnapshotSummary, LivePoolAdminError>,
    wants_json: bool,
    units: ByteUnits,
) -> LivePoolAdminResponse {
    match result {
        Ok(summary) if wants_json => LivePoolAdminResponse::ok_machine_json(
            json!({
                "ok": true,
                "outcome": outcome,
                "snapshot": tidefs_local_filesystem::volume_snapshot_json(&summary),
            })
            .to_string(),
        ),
        Ok(summary) => LivePoolAdminResponse::ok_text(format!(
            "{} {outcome}",
            standalone_volume_snapshot_line(&summary, units),
        )),
        Err(error) => LivePoolAdminResponse::error(1, error.message),
    }
}

#[cfg(feature = "block-volume")]
fn volume_clone_creation_response(
    request: &LivePoolAdminRequest,
    result: Result<tidefs_pool_runtime::VolumeCloneSummary, String>,
) -> LivePoolAdminResponse {
    let wants_json = request.output.wants_json();
    let units = request.byte_units;
    standalone_volume_clone_response(
        "created",
        result,
        wants_json,
        |summary| {
            (format!("volume clone '{}' source_snapshot='{}' source_volume='{}' kind=volume promoted={} generation={} size={} block_size={}", summary.path, summary.source_snapshot_path, summary.source_volume_path, summary.promoted, summary.generation, units.display(summary.geometry.capacity_bytes), units.display(u64::from(summary.geometry.block_size_bytes))), json!({"path": summary.path, "id": summary.clone_id.to_string(), "source_snapshot": summary.source_snapshot_path, "source_snapshot_id": summary.source_snapshot_id.to_string(), "source_volume": summary.source_volume_path, "source_volume_id": summary.source_volume_id.to_string(), "kind": "volume", "promoted": summary.promoted, "generation": summary.generation, "size": summary.geometry.capacity_bytes, "block_size": summary.geometry.block_size_bytes}))
        },
    )
}

#[cfg(feature = "block-volume")]
fn standalone_volume_clone_response<T>(
    outcome: &str,
    result: Result<T, String>,
    wants_json: bool,
    render: impl FnOnce(&T) -> (String, serde_json::Value),
) -> LivePoolAdminResponse {
    match result {
        Ok(summary) => {
            let (line, value) = render(&summary);
            if wants_json {
                return LivePoolAdminResponse::ok_machine_json(
                    json!({
                        "ok": true,
                        "outcome": outcome,
                        "clone": value,
                    })
                    .to_string(),
                );
            }
            LivePoolAdminResponse::ok_text(format!("{line} {outcome}"))
        }
        Err(error) => LivePoolAdminResponse::error(1, format!("snapshot clone: {error}")),
    }
}

#[cfg(feature = "block-volume")]
fn standalone_reclaim_json(
    candidate_objects: u64,
    handed_off_objects: u64,
    pending_objects: u64,
    pending_plans: u64,
    handoff_error: Option<&str>,
) -> serde_json::Value {
    json!({
        "authority": "pool-delete",
        "candidate_objects": candidate_objects,
        "handed_off_objects": handed_off_objects,
        "pending_objects": pending_objects,
        "pending_plans": pending_plans,
        "handoff_error": handoff_error,
        "secure_erasure": false,
    })
}

#[cfg(feature = "block-volume")]
fn standalone_reclaim_line(
    candidate_objects: u64,
    handed_off_objects: u64,
    pending_objects: u64,
    pending_plans: u64,
    handoff_error: Option<&str>,
) -> String {
    let mut line = format!(
        "reclaim authority=pool-delete candidates={} handed_off={} pending_objects={} pending_plans={} secure_erasure=false",
        candidate_objects,
        handed_off_objects,
        pending_objects,
        pending_plans,
    );
    if let Some(error) = handoff_error {
        line.push_str(&format!(" handoff_error={error}"));
    }
    line
}

#[cfg(feature = "block-volume")]
fn standalone_volume_snapshot_line(summary: &PoolVolumeSnapshotSummary, units: ByteUnits) -> String {
    format!(
        "volume snapshot '{}' source='{}' kind=volume source_generation={} snapshot_generation={} size={} block_size={}",
        summary.path,
        summary.source_path,
        summary.source_generation,
        summary.snapshot_generation,
        units.display(summary.geometry.capacity_bytes),
        units.display(u64::from(summary.geometry.block_size_bytes)),
    )
}

fn unsupported_admin_command_response(request: &LivePoolAdminRequest) -> LivePoolAdminResponse {
    let (command, operation) = request.command.parts();
    let surface = match request.command {
        LivePoolAdminCommand::DatasetRotateKey => "pool",
        _ if command == "dataset" => request_arg_str(&request.args, "type")
            .ok()
            .flatten()
            .filter(|value| matches!(*value, "filesystem" | "volume"))
            .unwrap_or("object"),
        _ => command,
    };
    live_admin_typed_error(LivePoolAdminError::unsupported_command(surface, operation))
}

fn pool_status_owner_busy() -> LivePoolAdminResponse {
    LivePoolAdminResponse::error_machine_json(
        1,
        "live Pool owner busy or unavailable; retry pool status",
        json!({
            "kind": "owner_busy", "command": "pool", "operation": "status",
            "retryable": true,
        })
        .to_string(),
    )
}

impl LiveOwnerAdmin {
    fn primary_read_cache_report(&self) -> Option<MountedCacheReport> {
        match self {
            Self::Fuse { dataset_replacement, .. } => {
                let mut report = MountedCacheReport::empty();
                report.sample_read(dataset_replacement);
                Some(report)
            }
            #[cfg(feature = "block-volume")]
            Self::StandaloneBlock { .. } => None,
        }
    }

    fn primary_cache_report(&self) -> Option<MountedCacheReport> {
        match self {
            Self::Fuse { dataset_replacement, .. } => {
                let mut report = MountedCacheReport::empty();
                report.include(dataset_replacement);
                Some(report)
            }
            #[cfg(feature = "block-volume")]
            Self::StandaloneBlock { .. } => None,
        }
    }
}

fn pool_read_cache_status(
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    activity_only: bool,
    #[cfg(target_os = "linux")] mounts: Option<&Arc<Mutex<SecondaryFilesystemMounts>>>,
) -> LivePoolAdminResponse {
    let (pool_owner, primary, (host_admission, host_bypass_reason)) = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, dataset_replacement, cache_host_admission, .. } =>
            (pool_owner, dataset_replacement, *cache_host_admission),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => return LivePoolAdminResponse::error_machine_json(
            1, "mounted read-cache status requires a filesystem owner",
            json!({"kind": "unsupported_command", "command": "pool", "operation": "status"}).to_string(),
        ),
    };
    #[cfg(target_os = "linux")]
    let mounts = match mounts.map(|mounts| mounts.try_lock()).transpose() {
        Ok(mounts) => mounts,
        Err(std::sync::TryLockError::WouldBlock) => return pool_status_owner_busy(),
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        }
    };
    if activity_only {
        let primary_report = || {
            let mut report = MountedCacheActivity::new(
                Some(ReadCacheStats::default()), Some(GetattrActivity::default()),
            );
            report.sample(primary);
            report
        };
        #[cfg(target_os = "linux")]
        let report = mounts.as_ref().map_or_else(primary_report, |mounts| mounts.cache_activity_report(primary));
        #[cfg(not(target_os = "linux"))]
        let report = primary_report();
        #[cfg(target_os = "linux")]
        drop(mounts);
        return LivePoolAdminResponse::ok_machine_json(json!({
            "pool_name": manifest.pool_name,
            "pool_uuid": manifest.pool_uuid,
            "cache_only": true,
            "activity_only": true,
            "mounted_cache_host_admission": host_admission,
            "mounted_cache_host_bypass_reason": host_bypass_reason,
            "mounted_read_cache": report.reads_json(manifest.cache_import_id.as_deref()),
            "mounted_getattr_cache": report.attrs,
        }).to_string());
    }
    #[cfg(target_os = "linux")]
    let report = match mounts {
        Some(mounts) => mounts.read_cache_report(admin),
        None => admin.primary_read_cache_report(),
    };
    #[cfg(not(target_os = "linux"))]
    let report = admin.primary_read_cache_report();
    // The registry and cache locks are gone before the governor sample.
    let budget = pool_owner.read_cache_budget().0;
    let Some(charges) = budget.try_mounted_read_cache_charges() else {
        return pool_status_owner_busy();
    };
    let cache = read_cache_status_json(
        manifest.cache_import_id.as_deref(), report.as_ref(), charges.used, charges.limit,
        charges.dataset_limit, &charges.datasets, charges.buffered_manifest,
    );
    LivePoolAdminResponse::ok_machine_json(
        json!({
            "pool_name": manifest.pool_name,
            "pool_uuid": manifest.pool_uuid,
            "cache_only": true,
            "mounted_cache_host_admission": charges.host_admission,
            "mounted_cache_host_bypass_reason": charges.host_bypass_reason,
            "mounted_read_cache": cache,
        })
        .to_string(),
    )
}

fn read_cache_status_json(
    import_id: Option<&str>,
    report: Option<&MountedCacheReport>,
    used: u64,
    limit: u64,
    dataset_limit: u64,
    rows: &[tidefs_cache_core::governor::GovernorPartitionCharge],
    buffered_manifest: Option<(tidefs_cache_core::BudgetPartitionKey, u64)>,
) -> serde_json::Value {
    let stats = report.and_then(|report| report.reads.as_ref());
    let datasets: Vec<_> = rows.iter().map(|row| {
        let active = stats.and_then(|s| s.by_dataset.get(row.partition.as_bytes()));
        json!({
            "dataset_id": row.partition.to_string(),
            "retained_bytes": row.used,
            "buffered_manifest_bytes": buffered_manifest.filter(|(dataset, _)| *dataset == row.partition)
                .map_or(0, |(_, bytes)| bytes),
            "mount_activity": active.map(|s| s.activity),
            "mount_residency": active.map(|s| s.residency),
            "mount_history": active.map(|s| s.history),
        })
    }).collect();
    json!({
        "import_id": import_id,
        "retained_bytes": used,
        "buffered_manifest_bytes": buffered_manifest.map_or(0, |(_, bytes)| bytes),
        "limit_bytes": limit,
        "dataset_limit_bytes": dataset_limit,
        "datasets": datasets,
        "sampling": report.map(|r| r.read_sampling),
        "activity": report.and_then(MountedCacheReport::pool_read_activity),
        "retired_activity": report.and_then(|r| r.retired_reads),
        "residency": stats.map(|s| s.pool.residency),
        "history": stats.map(|s| s.pool.history),
        "uncharged_history": stats.map(|s| s.uncharged_history(rows).map(|(key, sample)| json!({
            "dataset_id": key.to_string(), "mount_history": sample.history, "mount_activity": sample.activity,
        })).collect::<Vec<_>>()),
        "uncharged_activity": stats.map(|s| s.uncharged_activity(rows).map(|(key, sample)| json!({
            "dataset_id": key.to_string(), "mount_activity": sample.activity,
        })).collect::<Vec<_>>()),
        "idle_datasets": stats.map(|s| s.idle_datasets(rows).map(|key| key.to_string()).collect::<Vec<_>>()),
    })
}

fn pool_status(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    cache_report: Option<MountedCacheReport>,
    filesystem_close_error: Option<&str>,
    #[cfg(feature = "block-volume")] block_export: &SharedBlockExport,
) -> LivePoolAdminResponse {
    if let Err(err) = validate_request_arg_names(&request.args, &[]) {
        return live_admin_typed_error(err);
    }

    let read_stats = cache_report.as_ref().and_then(|report| report.reads.as_ref());
    let read_activity = cache_report.as_ref().and_then(MountedCacheReport::pool_read_activity);
    let read_sampling = cache_report.as_ref().map(|report| report.read_sampling);
    #[cfg(target_os = "linux")]
    let kernel_directory_cache = cache_report.as_ref().map(|report| &report.kernel_directory_cache);
    let attr_stats = cache_report.as_ref().and_then(MountedCacheReport::pool_getattr_sample);
    let attr_residency = cache_report.as_ref().and_then(|report| report.attrs).map(GetattrSample::residency);
    let attr_sampling = cache_report.as_ref().map(|report| report.attr_sampling);
    use tidefs_cache_core::BudgetCategory::{DataCache, InodeState};
    let (topology, reopen_required, carrier_statfs, capacity, read_cache_budget, inode_stats,
        data_charges, inode_rows, release_debt, dirty) = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => {
            // The engine's statfs would acquire this owner internally. Take
            // the owner just once, without waiting behind member I/O, and
            // use the ordinary statfs projection while it is held.
            let Some(mut owner) = pool_owner.try_borrow_mut() else {
                return pool_status_owner_busy();
            };
            let statfs = (!manifest.mountpoint.is_empty()).then(|| {
                owner.status_statfs()
                    .map_err(|errno| format!("live owner statfs failed with {errno:?}"))
            });
            let budget = pool_owner.read_cache_budget().0;
            let data_charges = budget.mounted_read_cache_charges();
            (
                owner.pool_topology_status(),
                owner.mutation_requires_reopen(),
                statfs,
                owner.pool_runtime().physical_capacity(),
                Some(budget.clone()),
                Some(owner.inode_arc_stats()),
                Some(data_charges),
                budget.partition_charges(InodeState),
                owner.pool_runtime().volume_reclaim_debt(),
                (owner.pool_runtime().dirty_bytes(), owner.pool_runtime().dirty_limit()),
            )
        }
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { runtime } => match runtime.try_lock() {
            Ok(runtime) => (
                runtime.pool().topology_status(),
                runtime.publication_requires_reopen(),
                None,
                runtime.physical_capacity(),
                None,
                None,
                None,
                Vec::new(),
                runtime.volume_reclaim_debt(),
                (runtime.dirty_bytes(), runtime.dirty_limit()),
            ),
            Err(std::sync::TryLockError::WouldBlock) => return pool_status_owner_busy(),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return LivePoolAdminResponse::error(1, "shared Pool runtime lock poisoned");
            }
        },
    };
    // Topology and allocator accounting are separate observations. Keep both
    // (and the carrier's own statfs result) even when one measurement fails.
    let physical_capacity = capacity
        .map(|capacity| PoolStatusPhysicalCapacity {
            total_bytes: capacity.total_bytes,
            used_bytes: capacity.used_bytes,
            available_bytes: capacity.available_bytes,
            object_count: capacity.object_count,
        })
        .map_err(|error| error.to_string());
    let carrier_statfs = carrier_statfs
        .as_ref()
        .map(|result| result.as_ref().map_err(String::as_str));
    let physical_capacity = physical_capacity.as_ref().map_err(String::as_str);
    let cache_status = |category| read_cache_budget.as_ref().map(|budget| {
        if category == DataCache {
            let charges = data_charges.as_ref().expect("filesystem cache charges");
            return (charges.used, charges.limit, charges.dataset_limit, charges.datasets.as_slice());
        }
        let used = inode_rows.iter().map(|row| row.used).sum::<u64>();
        (used, budget.category_cap(category), budget.partition_protected_limit(category), inode_rows.as_slice())
    });
    let buffered_manifest = data_charges.as_ref().and_then(|charges| charges.buffered_manifest);
    let pool_manifest_bytes = buffered_manifest.map_or(0, |(_, bytes)| bytes);
    let dataset_manifest_bytes = |partition| {
        buffered_manifest.filter(|(dataset, _)| *dataset == partition).map_or(0, |(_, bytes)| bytes)
    };
    #[cfg(feature = "block-volume")]
    let attachments = match block_export.state.try_lock() {
        Ok(state) => state.active.iter().map(|(name, attachment)| {
            (name.clone(), attachment.device.map(|id| format!("/dev/ublkb{id}")))
        }).collect::<Vec<_>>(),
        Err(std::sync::TryLockError::WouldBlock) => return pool_status_owner_busy(),
        Err(std::sync::TryLockError::Poisoned(_)) => return LivePoolAdminResponse::error(1, "active block export lock poisoned"),
    };
    let primitive_counts = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner.primitive_dispatches()
            .map(|counts| (counts, pool_owner.parity_dispatches())),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => None,
    };
    let direct_manifest = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => Some(pool_owner.direct_manifest_cache_stats()),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => None,
    };
    #[cfg(target_os = "linux")]
    let scrub_observations = match admin {
        LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner.hosted_scrub_observations(),
        #[cfg(feature = "block-volume")]
        LiveOwnerAdmin::StandaloneBlock { .. } => None,
    };
    let access = pool_status_access(topology.read_only, reopen_required);
    if request.output.wants_json() {
        let mut status =
            pool_status_json(manifest, carrier_statfs, physical_capacity, &topology, access);
        status["pool_dirty"] = json!({"current_bytes": dirty.0, "limit_bytes": dirty.1});
        #[cfg(target_os = "linux")]
        {
            let service = match admin {
                LiveOwnerAdmin::Fuse { pool_owner, .. } => pool_owner.host_io(),
                #[cfg(feature = "block-volume")]
                LiveOwnerAdmin::StandaloneBlock { runtime } => runtime.host_io(),
            };
            if let Some(service) = service {
                let mut lanes = json!({});
                for (lane, slots, held, terminal) in service.activity() {
                    lanes[lane] = json!({"slots": slots, "held": held, "terminal": terminal});
                    if lane == "read" {
                        let (members, windows) = service.read_terminals();
                        lanes[lane]["terminal"] = json!(members.saturating_add(windows));
                        lanes[lane]["window_terminal"] = json!(windows);
                        lanes[lane]["member_terminal"] = json!(members);
                    } else if lane == "write" {
                        let (sources, installs) = service.write_terminals();
                        lanes[lane]["terminal"] = json!(sources.saturating_add(installs));
                        lanes[lane]["predecessor_terminal"] = json!(sources);
                        lanes[lane]["install_terminal"] = json!(installs);
                    }
                }
                status["host_io"] = json!({
                    "provider_pid": service.provider_pid(), "lost": service.lost(),
                    "selecting": service.transactions().checkpoint_active(), "installing": service.transactions().installing(),
                    "lanes": lanes,
                });
                if let Some((ordinary, [read, write, write_input], [deferred, cold, warm])) = service.primitive_pressure_status() {
                    status["host_io"]["primitive_pressure"] = json!({
                        "ordinary_debits": ordinary,
                        "posted": {"read": read, "write": write, "write_input": write_input},
                        "deferrals": deferred, "cold_batches": cold, "warm_batches": warm,
                    });
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(records) = scrub_observations {
            status["host_scrub_verified_records"] = json!(records);
        }
        if let Some(([checksum, encode, decode, encrypt, decrypt, verify], parity)) = primitive_counts {
            let mut counters = json!({
                "checksum": checksum, "encode": encode, "decode": decode,
                "encrypt": encrypt, "decrypt": decrypt, "verify": verify,
            });
            if let Some([generate, reconstruct]) = parity {
                counters["parity_generate"] = json!(generate);
                counters["parity_reconstruct"] = json!(reconstruct);
            }
            status["primitive_dispatches"] = counters;
        }
        if let Some(error) = filesystem_close_error {
            status["filesystem_close_error"] = json!(error);
        }
        status["volume_reclaim"] = json!({
            "pending_plans": release_debt.pending_plans,
            "pending_objects": release_debt.pending_objects,
        });
        #[cfg(feature = "block-volume")]
        {
            status["block_attachments"] = json!(attachments.iter().map(|(name, device)| json!({
                "volume": name, "device": device,
            })).collect::<Vec<_>>());
        }
        #[cfg(target_os = "linux")]
        if let Some(directory) = kernel_directory_cache {
            status["kernel_directory_cache"] = json!(directory);
        }
        if let Some(charges) = &data_charges {
            status["mounted_cache_host_admission"] = json!(charges.host_admission);
            status["mounted_cache_host_bypass_reason"] = json!(charges.host_bypass_reason);
        }
        if let Some((used, limit, dataset_limit, rows)) = cache_status(DataCache) {
            status["mounted_read_cache"] = read_cache_status_json(
                manifest.cache_import_id.as_deref(), cache_report.as_ref(), used, limit,
                dataset_limit, rows, buffered_manifest,
            );
        }
        if let Some((used, limit, dataset_limit, rows)) = cache_status(InodeState) {
            let datasets: Vec<_> = rows.iter().map(|row| {
                let mut dataset = json!({"dataset_id": row.partition.to_string(), "retained_bytes": row.used});
                if let Some(stats) = &inode_stats {
                    dataset["balance"] = json!(stats.by_dataset.get(row.partition.as_bytes()));
                    dataset["allocation_maps"] = json!(stats.allocation_maps_by_dataset.get(row.partition.as_bytes()));
                }
                dataset
            }).collect();
            let mut cache = json!({"retained_bytes": used, "limit_bytes": limit,
                "dataset_limit_bytes": dataset_limit, "datasets": datasets});
            if let Some(stats) = &inode_stats {
                cache["getattr"] = json!(attr_stats);
                cache["getattr_residency"] = json!(attr_residency);
                cache["getattr_sampling"] = json!(attr_sampling);
                cache["activity"] = json!(stats.activity);
                cache["residency"] = json!(stats.residency);
                cache["allocation_maps"] = json!(stats.allocation_maps);
            }
            status["mounted_inode_cache"] = cache;
        }
        if let Some(report) = direct_manifest {
            status["mounted_direct_manifest_cache"] = json!({
                "pool": report.pool,
                "datasets": report.datasets.iter().map(|(id, stats)| json!({
                    "dataset_id": tidefs_dataset_lifecycle::DatasetId::from_bytes(*id).to_string(),
                    "stats": stats,
                })).collect::<Vec<_>>(),
            });
        }
        LivePoolAdminResponse::ok_machine_json(status.to_string())
    } else {
        let mut text = pool_status_text(
            manifest,
            request.byte_units,
            carrier_statfs,
            physical_capacity,
            &topology,
            access,
        );
        #[cfg(target_os = "linux")]
        if let Some(records) = scrub_observations {
            use std::fmt::Write as _;
            let _ = write!(text, "\n  host scrub verified records since import: {records}");
        }
        if let Some(([checksum, encode, decode, encrypt, decrypt, verify], parity)) = primitive_counts {
            use std::fmt::Write as _;
            let _ = write!(text, "\n  worker dispatches since import: checksum={checksum} encode={encode} decode={decode} encrypt={encrypt} decrypt={decrypt} verify={verify}");
            if let Some([generate, reconstruct]) = parity {
                let _ = write!(text, " parity_generate={generate} parity_reconstruct={reconstruct}");
            }
        }

        {
            use std::fmt::Write;
            if let Some(error) = filesystem_close_error {
                let _ = write!(text, "\n  filesystem close error: {}", error.escape_debug());
            }
            let _ = write!(text, "\n  volume reclaim: pending_plans={} pending_objects={}",
                release_debt.pending_plans, release_debt.pending_objects);
        }
        #[cfg(feature = "block-volume")]
        for (name, device) in attachments {
            use std::fmt::Write;
            let device = device.as_deref().unwrap_or("starting");
            let _ = write!(text, "\n  block attachment: {name} {device}");
        }
        #[cfg(target_os = "linux")]
        if let Some(directory) = kernel_directory_cache {
            use std::fmt::Write;
            let _ = write!(text, "\n  kernel directory cache policy: host_fuse_mounts={} listing_retention_mounts={} plus_child_retention_mounts={}",
                directory.host_fuse_mounts, directory.listing_retention_mounts, directory.plus_child_retention_mounts);
        }
        if let Some(charges) = &data_charges {
            use std::fmt::Write;
            let _ = write!(
                text,
                "\n  mounted cache host admission: {}",
                charges.host_admission
            );
            if let Some(reason) = charges.host_bypass_reason {
                let _ = write!(text, "\n  mounted cache host bypass reason: {reason}");
            }
        }
        for (name, category) in [("mounted read cache", DataCache), ("mounted inode cache", InodeState)] {
            let Some((used, limit, dataset_limit, rows)) = cache_status(category) else { continue };
            use std::fmt::Write;
            let _ = write!(text, "\n  {name}: {used}/{limit} bytes, {dataset_limit} bytes per dataset");
            let arc = inode_stats.as_ref().filter(|_| category == InodeState);
            if category == DataCache {
                let import_id = manifest.cache_import_id.as_deref().unwrap_or("unavailable");
                let _ = write!(text, "\n    import ID: {import_id}");
                let _ = write!(text, "\n    buffered manifest: {pool_manifest_bytes} bytes");
                if let Some(sample) = read_sampling {
                    let _ = write!(text, "\n    cache sampling: {sample}");
                } else {
                    text.push_str("\n    cache sampling: unavailable");
                }
                if let Some(activity) = read_activity {
                    let _ = write!(text, "\n    activity since import: {activity}");
                } else {
                    text.push_str("\n    activity since import: unavailable");
                }
                if let Some(activity) = cache_report.as_ref().and_then(|r| r.retired_reads) {
                    let _ = write!(text, "\n    activity from closed mounts: {activity}");
                } else {
                    text.push_str("\n    activity from closed mounts: unavailable");
                }
                if let Some(report) = read_stats {
                    let stats = &report.pool;
                    let _ = write!(text, "\n    payload now: {}", stats.residency);
                    let _ = write!(text, "\n    read history: {}", stats.history);
                    for (key, sample) in report.uncharged_history(rows) {
                        let _ = write!(text, "\n    uncharged history {key}: {}", sample.history);
                        let _ = write!(text, "\n    uncharged activity {key}: {}", sample.activity);
                    }
                    for (key, sample) in report.uncharged_activity(rows) {
                        let _ = write!(text, "\n    uncharged activity {key}: {}", sample.activity);
                    }
                    for key in report.idle_datasets(rows) {
                        let _ = write!(text, "\n    {key}: idle read cache (0 bytes)");
                    }
                } else {
                    text.push_str("\n    payload now: unavailable");
                    text.push_str("\n    read history: unavailable");
                }
            } else if let Some(stats) = arc {
                let _ = write!(text, "\n    inode ARC since import: {}", stats.activity);
                let _ = write!(text, "\n    inode ARC now: {}", stats.residency);
                let _ = write!(text, "\n    allocation maps: {}", stats.allocation_maps);
                if let Some(sampling) = attr_sampling {
                    let _ = write!(text, "\n    GETATTR sampling: {sampling}");
                } else {
                    text.push_str("\n    GETATTR sampling: unavailable");
                }
                if let Some(attrs) = attr_stats {
                    let _ = write!(text, "\n    GETATTR replies: {attrs}");
                } else {
                    text.push_str("\n    GETATTR replies: unavailable");
                }
                if let Some(residency) = attr_residency {
                    let _ = write!(text, "\n    GETATTR residency: {residency}");
                } else {
                    text.push_str("\n    GETATTR residency: unavailable");
                }
            }
            for row in rows {
                let _ = write!(text, "\n    {}: {} bytes", row.partition, row.used);
                if category == DataCache {
                    if let Some(active) = read_stats.and_then(|s| s.by_dataset.get(row.partition.as_bytes())) {
                        let _ = write!(text, ", active mounts: {}", active.activity);
                        let _ = write!(text, "\n      mounted payload: {}", active.residency);
                        let _ = write!(text, "\n      mounted history: {}", active.history);
                    } else {
                        text.push_str(", active mounts: unavailable\n      mounted payload: unavailable");
                        text.push_str("\n      mounted history: unavailable");
                    }
                    let bytes = dataset_manifest_bytes(row.partition);
                    let _ = write!(text, "\n      buffered manifest: {bytes} bytes");
                } else if let Some(stats) = arc {
                    if let Some(balance) = stats.by_dataset.get(row.partition.as_bytes()) {
                        let _ = write!(text, ", {balance}");
                    } else {
                        text.push_str(", inode ARC balance unavailable");
                    }
                    if let Some(maps) = stats.allocation_maps_by_dataset.get(row.partition.as_bytes()) {
                        let _ = write!(text, "\n      allocation maps: {maps}");
                    } else {
                        text.push_str("\n      allocation maps: unavailable");
                    }
                }
            }
        }
        if let Some(report) = direct_manifest {
            use std::fmt::Write;
            let _ = write!(text, "\n  pinned manifest cache (Pool): {}", report.pool);
            for (id, stats) in report.datasets {
                let dataset = tidefs_dataset_lifecycle::DatasetId::from_bytes(id);
                let _ = write!(text, "\n    pinned manifest dataset {dataset}: {stats}");
            }
        }
        // Keep the daemon's formatted text, but bind it to the same status
        // identity as the machine projection. A client must not parse titles.
        LivePoolAdminResponse::ok_machine_json(json!({
            "pool_name": manifest.pool_name,
            "pool_uuid": manifest.pool_uuid,
            "text": text,
        }).to_string())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PoolStatusPhysicalCapacity {
    total_bytes: u64,
    used_bytes: u64,
    available_bytes: u64,
    object_count: u64,
}

type PoolStatusStatFs<'a> = Option<Result<&'a tidefs_types_vfs_core::StatFs, &'a str>>;

fn pool_status_access(read_only: bool, reopen_required: bool) -> &'static str {
    match (reopen_required, read_only) {
        (true, _) => "ReopenRequired",
        (false, true) => "ReadOnly",
        (false, false) => "ReadWrite",
    }
}

fn pool_status_json(
    manifest: &LiveOwnerManifest,
    carrier_statfs: PoolStatusStatFs<'_>,
    physical_capacity: Result<&PoolStatusPhysicalCapacity, &str>,
    topology: &PoolTopologyStatus,
    access: &str,
) -> serde_json::Value {
    let members: Vec<_> = topology
        .members
        .iter()
        .map(pool_member_status_json)
        .collect();
    let statfs_json = carrier_statfs.and_then(Result::ok).map(|statfs| {
        json!({
            "block_size": statfs.block_size,
            "fragment_size": statfs.fragment_size,
            "total_blocks": statfs.total_blocks,
            "free_blocks": statfs.free_blocks,
            "avail_blocks": statfs.avail_blocks,
            "files": statfs.files,
            "files_free": statfs.files_free,
            "name_max": statfs.name_max,
            "fsid_hi": statfs.fsid_hi,
            "fsid_lo": statfs.fsid_lo,
        })
    });
    json!({
        "pool_name": manifest.pool_name,
        "pool_uuid": manifest.pool_uuid,
        "state": "Active",
        "owner_kind": manifest.owner_kind,
        "pid": manifest.pid,
        "owner_metadata_dir": manifest.backing_dir,
        "mountpoint": (!manifest.mountpoint.is_empty()).then_some(&manifest.mountpoint),
        "socket_path": manifest.socket_path,
        "health": pool_health_label(topology.health),
        "access": access,
        "members_expected": topology.expected_members,
        "members_present": topology.present_members,
        "members_missing": topology.missing_members,
        "members": members,
        "physical_capacity": physical_capacity.ok().map(|capacity| json!({
            "total_bytes": capacity.total_bytes,
            "used_bytes": capacity.used_bytes,
            "available_bytes": capacity.available_bytes,
            "object_count": capacity.object_count,
        })),
        "physical_capacity_error": physical_capacity.err(),
        "carrier_statfs": statfs_json,
        "carrier_statfs_error": carrier_statfs.and_then(Result::err),
    })
}

fn pool_member_status_json(member: &PoolMemberStatus) -> serde_json::Value {
    json!({
        "index": member.device_index,
        "guid": hex_uuid(&member.device_guid),
        "runtime_locator": member.runtime_locator.as_ref().map(|path| path.display().to_string()),
        "presence": if member.present { "Present" } else { "Missing" },
        "operational_state": member.operational_state.map(|state| format!("{state:?}")),
    })
}

fn pool_status_text(
    manifest: &LiveOwnerManifest,
    units: ByteUnits,
    carrier_statfs: PoolStatusStatFs<'_>,
    physical_capacity: Result<&PoolStatusPhysicalCapacity, &str>,
    topology: &PoolTopologyStatus,
    access: &str,
) -> String {
    let mut text = format!(
        "pool: {}\n  pool uuid:   {}\n  state:       Active\n  health:      {}\n  access:      {}\n  owner:       {} (pid {})\n  owner metadata dir: {}\n  mountpoint:  {}\n  members:     expected={} present={} missing={}",
            manifest.pool_name,
            manifest.pool_uuid,
            pool_health_label(topology.health),
            access,
            manifest.owner_kind,
            manifest.pid,
            manifest.backing_dir,
            if manifest.mountpoint.is_empty() { "not mounted" } else { &manifest.mountpoint },
            topology.expected_members,
            topology.present_members,
            topology.missing_members,
        );
    match physical_capacity {
        Ok(capacity) => text.push_str(&format!(
            "\n  physical bytes: total={} used={} available={} objects={}",
            units.display(capacity.total_bytes),
            units.display(capacity.used_bytes),
            units.display(capacity.available_bytes),
            capacity.object_count,
        )),
        Err(error) => text.push_str(&format!("\n  physical bytes: unavailable ({error})")),
    }
    match carrier_statfs {
        Some(Ok(statfs)) => text.push_str(&format!(
            "\n  carrier statfs blocks: total={} free={} avail={}\n  carrier statfs files: total={} free={}",
            statfs.total_blocks,
            statfs.free_blocks,
            statfs.avail_blocks,
            statfs.files,
            statfs.files_free,
        )),
        Some(Err(error)) => text.push_str(&format!("\n  carrier statfs: unavailable ({error})")),
        None => {}
    }
    for member in &topology.members {
        text.push_str(&format!(
            "\n  member {}:   {} {} locator={} state={}",
            member.device_index,
            hex_uuid(&member.device_guid),
            if member.present { "Present" } else { "Missing" },
            member
                .runtime_locator
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".to_string()),
            member
                .operational_state
                .map(|state| format!("{state:?}"))
                .unwrap_or_else(|| "-".to_string()),
        ));
    }
    text
}

const fn pool_health_label(health: PoolHealth) -> &'static str {
    match health {
        PoolHealth::Online => "Online",
        PoolHealth::Degraded => "Degraded",
        PoolHealth::Faulted => "Faulted",
        PoolHealth::Suspended => "Suspended",
    }
}

fn already_owned(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    has_filesystem_mount: bool,
) -> LivePoolAdminResponse {
    let (read_only, no_mount, mountpoint) = match pool_import_request_args(&request.args) {
        Ok(args) => args,
        Err(err) => return live_admin_typed_error(err),
    };
    if read_only && !manifest.read_only {
        return LivePoolAdminResponse::error(
            1,
            "pool is already imported with a writable owner; export it before importing read-only",
        );
    }

    if no_mount && has_filesystem_mount {
        return LivePoolAdminResponse::error(
            1,
            "pool is already imported and filesystems are mounted; import --no-mount does not unmount them",
        );
    }

    if let Some(path) = mountpoint {
        if Path::new(path).canonicalize().ok().as_deref() != Some(Path::new(&manifest.mountpoint)) {
            return LivePoolAdminResponse::error(1, "pool is already imported; import does not move its mount");
        }
    }

    let value = json!({
        "pool_name": manifest.pool_name,
        "pool_uuid": manifest.pool_uuid,
        "state": "Active",
        "owner_kind": manifest.owner_kind,
        "pid": manifest.pid,
        "backing_dir": manifest.backing_dir,
        "mountpoint": (!no_mount && !manifest.mountpoint.is_empty()).then_some(&manifest.mountpoint),
        "operation": "import",
        "already_owned": true,
        "read_only": manifest.read_only,
    });
    if request.output.wants_json() {
        LivePoolAdminResponse::ok_machine_json(value.to_string())
    } else {
        LivePoolAdminResponse::ok_text(format!(
            "pool already imported: {}\n  owner:      {} (pid {})\n  mountpoint: {}\n  import mode: {}",
            manifest.pool_name, manifest.owner_kind, manifest.pid,
            if no_mount || manifest.mountpoint.is_empty() { "not mounted" } else { &manifest.mountpoint },
            if manifest.read_only { "read-only" } else { "read-write" },
        ))
    }
}

fn mounted_filesystem_request(
    request: &LivePoolAdminRequest,
    name: &str,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    #[cfg(target_os = "linux")]
    if let Some(mounts) = &completion.state.secondary {
        let Ok(mounts) = mounts.lock() else {
            return LivePoolAdminResponse::error(1, "secondary filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let (id, primary_id) = {
            let owner = mounts.primary.borrow();
            (owner.dataset_catalog().lookup(name).ok(), owner.mounted_dataset_id())
        };
        let snapshot_scrub = request.command == LivePoolAdminCommand::SnapshotScrub;
        let not_mounted = || {
            if snapshot_scrub {
                filesystem_snapshot_unmounted(name)
            } else {
                let target = tidefs_dataset_lifecycle::qualified_dataset_name(&request.pool, name);
                LivePoolAdminResponse::error(1, format!("filesystem '{target}' is not mounted"))
            }
        };
        if let Some(mount) = mounts.mounts.iter().find(|mount| {
            id.as_ref().is_some_and(|id| id.as_bytes() == &mount.dataset_id)
        }) {
            if mount.session.finished() {
                return LivePoolAdminResponse::error(1, "filesystem is no longer mounted");
            }
            if !mount.unmount.is_visible_for_report() {
                return not_mounted();
            }
            return dispatch_to_filesystem_engine(&mount.engine, request);
        }
        let is_primary = id.is_some_and(|id| *id.as_bytes() == primary_id);
        if (is_primary && !mounts.primary_mount.as_ref().is_some_and(FuseExportUnmount::is_visible_for_report))
            || (snapshot_scrub && !is_primary)
        {
            return not_mounted();
        }
        // For unmatched defrag targets the engine still distinguishes missing,
        // unmounted, and non-filesystem datasets. Keep the registry lock held.
        return delegate_admin_request(request, admin);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (name, completion, shutdown);
    delegate_admin_request(request, admin)
}

fn create_dataset_request(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    admin: &LiveOwnerAdmin,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    let mount = match request_arg_bool(&request.args, "mount") {
        Ok(Some(true)) => true,
        Ok(_) => false,
        Err(err) => return live_admin_typed_error(err),
    };
    if !mount {
        return delegate_admin_request(request, admin);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (manifest, completion, shutdown);
        LivePoolAdminResponse::error(
            1,
            "automatic filesystem mounting requires a local Linux FUSE owner; use --no-mount",
        )
    }
    #[cfg(target_os = "linux")]
    {
        if manifest.rebuild_only {
            return LivePoolAdminResponse::error(
                1,
                "automatic filesystem mounting is unavailable during device rebuild",
            );
        }
        let Some(mounts) = &completion.state.secondary else {
            return LivePoolAdminResponse::error(
                1,
                "automatic filesystem mounting requires a local FUSE owner; use --no-mount",
            );
        };
        let Ok(mut mounts) = mounts.lock() else {
            return LivePoolAdminResponse::error(1, "secondary filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let dataset = match required_request_arg_str(&request.args, "target").and_then(|target| {
            target
                .strip_prefix(&request.pool)
                .and_then(|target| target.strip_prefix('/'))
                .ok_or_else(|| {
                    LivePoolAdminError::malformed(
                        "filesystem create requires a child of the owning pool",
                    )
                })
        }) {
            Ok(path) => path,
            Err(error) => return live_admin_typed_error(error),
        };
        if !matches!(
            request_arg_str(&request.args, "type"),
            Ok(Some("filesystem"))
        ) {
            return live_admin_malformed("only filesystems can be mounted on create");
        }
        if let Err(error) = mounts.close_result() {
            return LivePoolAdminResponse::error(1, format!(
                "automatic filesystem mounting requires all filesystems to close cleanly: {error}"
            ));
        }
        if let Err(response) = check_live_automatic_filesystem_create(request, &mounts.primary) {
            return response;
        }
        let mountpoint = match mounts.automatic_mountpoint(dataset, AutomaticMountPurpose::Create) {
            Ok(Some(path)) => path,
            Ok(None) => return LivePoolAdminResponse::error(1, "parent filesystem is not mounted; mount it first or use --no-mount"),
            Err(error) => return LivePoolAdminResponse::error(1, error),
        };
        let result = delegate_admin_request(request, admin);
        if result.exit_code != 0 {
            return result;
        }
        match mounts.open_carrier(manifest, dataset, &mountpoint, false, false) {
            Ok(mount) => {
                let path = mount.unmount.path.display().to_string();
                mounts.attach(mount);
                append_created_mountpoint(result, &path)
            }
            Err(error) => LivePoolAdminResponse::error(
                1,
                format!(
                    "filesystem '{}/{dataset}' was created but could not be mounted: {error}",
                    request.pool
                ),
            ),
        }
    }
}

#[cfg(target_os = "linux")]
fn append_created_mountpoint(
    mut response: LivePoolAdminResponse,
    path: &str,
) -> LivePoolAdminResponse {
    use tidefs_vfs_engine::LivePoolAdminResponseBody;
    match &mut response.body {
        LivePoolAdminResponseBody::Text(text) => {
            text.push_str("\n  mountpoint: ");
            text.push_str(path);
        }
        LivePoolAdminResponseBody::MachineJson(body) => {
            let Ok(serde_json::Value::Object(mut result)) = serde_json::from_str(body) else {
                return LivePoolAdminResponse::error(
                    1,
                    "filesystem mounted but the owner could not format its response",
                );
            };
            result.insert("mountpoint".into(), json!(path));
            *body = serde_json::Value::Object(result).to_string();
        }
        _ => {
            return LivePoolAdminResponse::error(
                1,
                "filesystem mounted but the owner returned an unexpected response",
            )
        }
    }
    response
}

fn unmount_filesystem_request(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    if let Err(error) = validate_request_arg_names(&request.args, &["dataset"]) {
        return live_admin_typed_error(error);
    }
    let dataset = match required_request_arg_str(&request.args, "dataset") {
        Ok(dataset) => dataset,
        Err(error) => return live_admin_typed_error(error),
    };
    #[cfg(target_os = "linux")]
    if let Some(mounts) = &completion.state.secondary {
        let Ok(mut mounts) = mounts.lock() else {
            return LivePoolAdminResponse::error(1, "filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        // Resolve current catalog identity without queuing behind member I/O.
        // Drop the borrow before the carrier drains: its teardown takes the owner.
        let id = match mounts.primary.try_borrow_mut() {
            Some(owner) => match owner.dataset_catalog().mount_lookup(dataset) {
                Ok(id) => *id.as_bytes(),
                Err(error) => return LivePoolAdminResponse::error(1, format!("filesystem '{dataset}': {error}")),
            },
            None => return live_admin_typed_error(LivePoolAdminError::owner_busy("filesystem", "unmount")),
        };
        if let Err(error) = mounts.unmount_one(dataset, id, || completion.accept_shutdown(shutdown))
        {
            return LivePoolAdminResponse::error(1, error);
        }
        let name = tidefs_dataset_lifecycle::qualified_dataset_name(&manifest.pool_name, dataset);
        return if request.output.wants_json() {
            LivePoolAdminResponse::ok_machine_json(json!({
                "ok": true,
                "operation": "unmount",
                "pool_name": manifest.pool_name,
                "pool_uuid": manifest.pool_uuid,
                "dataset": name,
            }).to_string())
        } else {
            LivePoolAdminResponse::ok_text(format!("Unmounted {name}"))
        };
    }
    let _ = (manifest, completion, shutdown, dataset);
    LivePoolAdminResponse::error(1, "the imported Pool owner does not support filesystem unmount")
}

fn mount_secondary_filesystem_request(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    completion: &PoolExportCompletion,
    shutdown: &AtomicBool,
) -> LivePoolAdminResponse {
    let (path, dataset, read_only) = match filesystem_mount_request_args(&request.args) {
        Ok(args) => args,
        Err(err) => return live_admin_typed_error(err),
    };
    #[cfg(target_os = "linux")]
    if let Some(mounts) = &completion.state.secondary {
        if manifest.rebuild_only {
            return LivePoolAdminResponse::error(
                1,
                "secondary filesystem mounts do not accept rebuild-only authority",
            );
        }
        let Ok(mut mounts) = mounts.lock() else {
            return LivePoolAdminResponse::error(1, "secondary filesystem mount lock poisoned");
        };
        if shutdown.load(Ordering::Acquire) {
            return LivePoolAdminResponse::error(1, "pool owner is shutting down");
        }
        let path = Path::new(path);
        if let Err(error) = inspect_mount_directory(path, true) {
            return LivePoolAdminResponse::error(1, error);
        }
        let managed_root = dataset == "root" && mounts.root_policy.is_some();
        if let Err(error) = mounts.finish_detached_carrier(dataset, managed_root, shutdown) {
            return LivePoolAdminResponse::error(1, error);
        }
        return match mounts.open_carrier(manifest, dataset, path, read_only, managed_root) {
            Ok(mount) => {
                let path = mount.unmount.path.display().to_string();
                let read_only = mount.read_only;
                mounts.attach(mount);
                if request.output.wants_json() {
                    LivePoolAdminResponse::ok_machine_json(json!({
                        "ok": true,
                        "operation": "mount",
                        "pool_name": manifest.pool_name,
                        "pool_uuid": manifest.pool_uuid,
                        "dataset": dataset,
                        "mountpoint": path,
                        "read_only": read_only,
                    }).to_string())
                } else {
                    let access = if read_only { "read-only" } else { "read-write" };
                    LivePoolAdminResponse::ok_text(format!(
                        "Mounted {} at {path} ({access})",
                        tidefs_dataset_lifecycle::qualified_dataset_name(
                            &manifest.pool_name,
                            dataset
                        )
                    ))
                }
            }
            Err(error) => LivePoolAdminResponse::error(1, error),
        };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (completion, shutdown, read_only);
    filesystem_mount_refused(manifest, path, dataset)
}

fn filesystem_mount_refused(
    manifest: &LiveOwnerManifest,
    mountpoint: &str,
    dataset: &str,
) -> LivePoolAdminResponse {
    LivePoolAdminResponse::error(1, format!(
        "the {} owner for imported pool '{}' does not support mounting filesystem '{}' at '{}'",
        manifest.owner_kind, manifest.pool_name, dataset, mountpoint,
    ))
}

fn filesystem_mount_request_args(
    args: &LivePoolAdminArgs,
) -> Result<(&str, &str, bool), LivePoolAdminError> {
    validate_request_arg_names(args, &["mountpoint", "dataset", "read_only"])?;
    Ok((
        required_request_arg_str(args, "mountpoint")?,
        required_request_arg_str(args, "dataset")?,
        request_arg_bool(args, "read_only")?.unwrap_or(false),
    ))
}

fn pool_export(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    #[cfg(feature = "block-volume")] block_export: &SharedBlockExport,
    export_completion: &PoolExportCompletion,
    shutdown: &Arc<AtomicBool>,
) -> LivePoolAdminResponse {
    if let Err(err) = validate_pool_export_request_args(&request.args) {
        return live_admin_typed_error(err);
    }

    let request_shutdown = || export_completion.request_shutdown(shutdown);
    #[cfg(feature = "block-volume")]
    let result = shutdown_with_block_admission_closed(block_export, request_shutdown);
    #[cfg(not(feature = "block-volume"))]
    let result = request_shutdown();
    let mountpoint = match result {
        Ok(mountpoint) => mountpoint,
        Err(error) => {
            return LivePoolAdminResponse::error(
                1,
                format!("pool '{}' export refused: {error}", manifest.pool_name),
            );
        }
    };
    #[cfg(feature = "block-volume")]
    stop_active_block_exports(block_export);
    if let Err(error) = export_completion.wait() {
        return LivePoolAdminResponse::error(
            1,
            format!("pool '{}' export failed: {error}", manifest.pool_name),
        );
    }
    let mountpoint = mountpoint.as_deref().unwrap_or(&manifest.mountpoint);
    let value = json!({
        "pool_name": manifest.pool_name,
        "pool_uuid": manifest.pool_uuid,
        "state": "Exported",
        "owner_kind": manifest.owner_kind,
        "pid": manifest.pid,
        "backing_dir": manifest.backing_dir,
        "mountpoint": mountpoint,
        "operation": "export",
        "shutdown_requested": true,
        "shutdown_completed": true,
    });
    if request.output.wants_json() {
        LivePoolAdminResponse::ok_machine_json(value.to_string())
    } else {
        LivePoolAdminResponse::ok_text(format!(
            "pool exported: {}\n  owner:      {} (pid {})\n  mountpoint: {}\n  action:     live owner shutdown and Pool export completed",
            manifest.pool_name, manifest.owner_kind, manifest.pid, mountpoint
        ))
    }
}

fn pool_destroy_refused(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    mounted: Option<bool>,
) -> LivePoolAdminResponse {
    let details = match pool_destroy_refusal_details(request, manifest, mounted) {
        Ok(details) => details,
        Err(err) => return live_admin_typed_error(err),
    };
    let message = pool_destroy_refusal_message(&details, manifest);
    if request.output.wants_json() {
        LivePoolAdminResponse::error_machine_json(
            1,
            message.clone(),
            pool_destroy_refusal_json(&details, manifest, &message).to_string(),
        )
    } else {
        LivePoolAdminResponse::error(1, pool_destroy_refusal_text(&details, &message))
    }
}

fn live_admin_typed_error(err: LivePoolAdminError) -> LivePoolAdminResponse {
    match serde_json::to_string(&err.kind) {
        Ok(machine_json) => {
            LivePoolAdminResponse::error_machine_json(err.exit_code, err.message, machine_json)
        }
        Err(_) => LivePoolAdminResponse::error(err.exit_code, err.message),
    }
}

fn live_admin_malformed(message: impl Into<String>) -> LivePoolAdminResponse {
    live_admin_typed_error(LivePoolAdminError::malformed(message))
}

#[derive(Debug)]
struct PoolDestroyRefusalDetails {
    force: bool,
    zero_superblock: bool,
    mounted: Option<bool>,
    safe_path: String,
    shutdown_sequence: &'static str,
    label_superblock_action: &'static str,
    crash_retry: &'static str,
    claim_boundary: &'static str,
}

fn pool_destroy_refusal_details(
    request: &LivePoolAdminRequest,
    manifest: &LiveOwnerManifest,
    mounted: Option<bool>,
) -> Result<PoolDestroyRefusalDetails, LivePoolAdminError> {
    validate_request_arg_names(&request.args, &["force", "zero_superblock"])?;
    let force = request_arg_bool(&request.args, "force")?.unwrap_or(false);
    let zero_superblock = request_arg_bool(&request.args, "zero_superblock")?.unwrap_or(false);
    let safe_path = format!(
        "tidefsctl pool export {}; tidefsctl pool destroy {} --devices <exported-device>... --confirm-uuid <pool-uuid>{}",
        manifest.pool_name,
        manifest.pool_name,
        if zero_superblock {
            " --zero-superblock"
        } else {
            ""
        },
    );
    Ok(PoolDestroyRefusalDetails {
        force,
        zero_superblock,
        mounted,
        safe_path,
        shutdown_sequence: "export the Pool, wait for live-owner shutdown, then destroy exported storage with explicit --devices",
        label_superblock_action: "none",
        crash_retry: "no destructive live-owner action has started; retry after the pool is exported/offline",
        claim_boundary: "local-pool-device-lifecycle remains blocked until runtime/device evidence validates live-owner destroy behavior",
    })
}

fn pool_destroy_refusal_json(
    details: &PoolDestroyRefusalDetails,
    manifest: &LiveOwnerManifest,
    message: &str,
) -> serde_json::Value {
    json!({
        "ok": false,
        "code": "live-owner-pool-destroy-refused",
        "operation": "destroy",
        "pool_name": manifest.pool_name,
        "pool_uuid": manifest.pool_uuid,
        "state": if details.mounted == Some(true) { "DestroyRefusedLiveOwnerMounted" } else { "DestroyRefusedLiveOwner" },
        "owner_kind": manifest.owner_kind,
        "pid": manifest.pid,
        "backing_dir": manifest.backing_dir,
        "mountpoint": (!manifest.mountpoint.is_empty()
            && (manifest.owner_kind != "fuse" || details.mounted == Some(true))).then_some(&manifest.mountpoint),
        "force_requested": details.force,
        "zero_superblock_requested": details.zero_superblock,
        "allowed_states": ["exported-offline-explicit-devices"],
        "force_semantics": "force cannot override an imported or mounted live-owner refusal; the existing offline explicit-device destroy path keeps its confirmation semantics",
        "mounted_dataset_refusal": details.mounted,
        "shutdown_requested": false,
        "shutdown_sequence": details.shutdown_sequence,
        "label_superblock_action": details.label_superblock_action,
        "safe_path": details.safe_path.as_str(),
        "crash_retry": details.crash_retry,
        "product_claim_evidence": false,
        "claim_boundary": details.claim_boundary,
        "error": message,
    })
}

fn pool_destroy_refusal_message(
    details: &PoolDestroyRefusalDetails,
    manifest: &LiveOwnerManifest,
) -> String {
    let force = details.force;
    let zero_superblock = details.zero_superblock;
    let mount_state = match details.mounted {
        Some(true) => "filesystems are mounted",
        Some(false) => "no filesystems are mounted",
        None => "filesystem mount state is unknown",
    };
    format!(
        "live-owner pool destroy refused for imported pool '{}' (owner={} pid={}): {mount_state}; imported destruction is fail-closed; force_requested={force} cannot override this boundary; zero_superblock_requested={zero_superblock} is not applied while the owner is live; {}",
        manifest.pool_name, manifest.owner_kind, manifest.pid, details.shutdown_sequence
    )
}

fn pool_destroy_refusal_text(details: &PoolDestroyRefusalDetails, message: &str) -> String {
    format!(
        "{}\n  allowed_state: exported/offline pool with explicit --devices\n  shutdown_sequence: {}\n  label_superblock_action: {}\n  crash_retry: {}\n  safe_path: {}\n  claim_evidence: none; {}",
        message,
        details.shutdown_sequence,
        details.label_superblock_action,
        details.crash_retry,
        details.safe_path,
        details.claim_boundary
    )
}

fn validate_request_arg_names(
    args: &LivePoolAdminArgs,
    allowed: &[&str],
) -> Result<(), LivePoolAdminError> {
    if let Some(name) = args.0.keys().find(|name| !allowed.contains(&name.as_str())) {
        return Err(LivePoolAdminError::malformed(format!(
            "live-owner request has unsupported argument '{name}'"
        )));
    }
    Ok(())
}

fn pool_import_request_args(
    args: &LivePoolAdminArgs,
) -> Result<(bool, bool, Option<&str>), LivePoolAdminError> {
    validate_request_arg_names(args, &["read_only", "no_mount", "mountpoint"])?;
    let read_only = request_arg_bool(args, "read_only")?.unwrap_or(false);
    let no_mount = request_arg_bool(args, "no_mount")?.unwrap_or(false);
    let mountpoint = request_arg_str(args, "mountpoint")?;
    if no_mount && mountpoint.is_some() {
        return Err(LivePoolAdminError::malformed("'no_mount' and 'mountpoint' cannot be used together"));
    }
    Ok((read_only, no_mount, mountpoint))
}

fn validate_pool_export_request_args(args: &LivePoolAdminArgs) -> Result<(), LivePoolAdminError> {
    validate_request_arg_names(args, &["force"])?;
    request_arg_bool(args, "force")?;
    Ok(())
}

fn request_arg_bool(
    args: &LivePoolAdminArgs,
    name: &str,
) -> Result<Option<bool>, LivePoolAdminError> {
    match args.0.get(name) {
        None | Some(LivePoolAdminArg::Null) => Ok(None),
        Some(LivePoolAdminArg::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(LivePoolAdminError::malformed(format!(
            "live-owner request argument '{name}' must be a boolean"
        ))),
    }
}

fn request_arg_str<'a>(
    args: &'a LivePoolAdminArgs,
    name: &str,
) -> Result<Option<&'a str>, LivePoolAdminError> {
    match args.0.get(name) {
        None | Some(LivePoolAdminArg::Null) => Ok(None),
        Some(LivePoolAdminArg::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(LivePoolAdminError::malformed(format!(
            "live-owner request argument '{name}' must be a string"
        ))),
    }
}

#[cfg(feature = "block-volume")]
fn request_arg_u64(
    args: &LivePoolAdminArgs,
    name: &str,
) -> Result<Option<u64>, LivePoolAdminError> {
    match args.0.get(name) {
        None | Some(LivePoolAdminArg::Null) => Ok(None),
        Some(LivePoolAdminArg::U64(value)) => Ok(Some(*value)),
        Some(_) => Err(LivePoolAdminError::malformed(format!(
            "live-owner request argument '{name}' must be an unsigned integer"
        ))),
    }
}

#[cfg(feature = "block-volume")]
fn request_arg_u16(
    args: &LivePoolAdminArgs,
    name: &str,
) -> Result<Option<u16>, LivePoolAdminError> {
    request_arg_u64(args, name)?
        .map(|value| {
            u16::try_from(value).map_err(|_| {
                LivePoolAdminError::malformed(format!(
                    "live-owner request argument '{name}' exceeds u16"
                ))
            })
        })
        .transpose()
}

fn hex_uuid(uuid: &[u8; 16]) -> String {
    uuid.iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "block-volume")]
    use tidefs_block_volume_adapter_daemon::storage_backend::PoolRuntime;
    use tidefs_local_object_store::device::DeviceState;

    #[test]
    fn stalled_reply_writer_finishes_during_shutdown() {
        use std::sync::mpsc;

        let (mut owner, mut client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);
        let (send, receive) = mpsc::channel();
        let writer = thread::spawn(move || {
            // More than the socket can buffer without a reader.
            let reply = vec![b'x'; 8 * 1024 * 1024];
            send.send(write_live_owner_reply(&mut owner, &reply, &stop)).unwrap();
        });
        let mut first = [0];
        let first_read = client.read_exact(&mut first);
        let while_active = receive.recv_timeout(Duration::from_millis(750));
        shutdown.store(true, Ordering::Release);
        let during_shutdown = receive.recv_timeout(Duration::from_secs(8));
        // Release the baseline's blocked writer before asserting the outcome.
        drop(client);
        writer.join().unwrap();

        first_read.unwrap();
        assert_eq!(first, *b"x");
        assert!(matches!(while_active, Err(mpsc::RecvTimeoutError::Timeout)));
        let result = during_shutdown.expect("reply writer did not drain before the test cutoff");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    fn manifest() -> LiveOwnerManifest {
        LiveOwnerManifest {
            cache_import_id: Some("24".repeat(16)),
            protocol: "tidefs-live-owner-admin-v1".to_string(),
            owner_kind: "fuse".to_string(),
            pool_name: "tank".to_string(),
            pool_uuid: "0123456789abcdeffedcba9876543210".to_string(),
            pid: 42,
            backing_dir: "/var/lib/tidefs/tank".to_string(),
            mountpoint: "/mnt/tank".to_string(),
            socket_path: "/run/tidefs/pools/tank/owner.sock".to_string(),
            read_only: false,
            rebuild_only: false,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires /dev/fuse and a private Linux mount namespace with private /run"]
    fn mounted_scheduler_defers_on_managed_root_replacement() {
        use std::sync::mpsc;
        use tidefs_background_scheduler::{
            BackgroundScheduler, BackgroundService, ServiceBudget, ServiceError, ServicePriority,
            TickReport,
        };
        use tracing_subscriber::{layer::Context, prelude::*, registry::LookupSpan, Layer};

        struct LookupGate {
            entered: mpsc::Sender<()>,
            resume: mpsc::Receiver<()>,
        }
        #[derive(Clone, Default)]
        struct PauseLookup(Arc<Mutex<Option<LookupGate>>>);
        impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for PauseLookup {
            fn on_enter(&self, id: &tracing::span::Id, context: Context<'_, S>) {
                if context
                    .span(id)
                    .is_some_and(|span| span.name() == "dispatch_lookup")
                {
                    let gate = self.0.lock().unwrap().take();
                    if let Some(gate) = gate {
                        let _ = gate.entered.send(());
                        let _ = gate.resume.recv_timeout(Duration::from_secs(8));
                    }
                }
            }
        }

        struct OneTick(bool);
        impl BackgroundService for OneTick {
            fn name(&self) -> &'static str {
                "test-maintenance"
            }
            fn priority(&self) -> ServicePriority {
                ServicePriority::BestEffort
            }
            fn has_work(&self) -> bool {
                self.0
            }
            fn tick(&mut self, _: &ServiceBudget) -> Result<TickReport, ServiceError> {
                self.0 = false;
                Ok(TickReport {
                    processed: 1,
                    items_consumed: 1,
                    ..TickReport::default()
                })
            }
        }

        fn offer_tick(scheduler: &Mutex<Option<BackgroundScheduler>>) -> u64 {
            scheduler
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .tick_if_idle()
                .map_or(0, |report| report.total_processed)
        }

        fn request(
            owner: &LiveOwnerHandle,
            command: LivePoolAdminCommand,
            path: Option<&Path>,
            read_only: bool,
        ) {
            let mut request = LivePoolAdminRequest::new(command, "tidefs");
            request
                .args
                .0
                .insert("dataset".into(), LivePoolAdminArg::String("root".into()));
            if let Some(path) = path {
                request.args.0.insert(
                    "mountpoint".into(),
                    LivePoolAdminArg::String(path.to_str().unwrap().into()),
                );
                request
                    .args
                    .0
                    .insert("read_only".into(), LivePoolAdminArg::Bool(read_only));
            }
            let mut stream =
                UnixStream::connect(&owner.endpoint.as_ref().unwrap().socket_path).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            writeln!(stream, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut response = String::new();
            BufReader::new(stream).read_line(&mut response).unwrap();
            let response: LivePoolAdminResponse = serde_json::from_str(&response).unwrap();
            assert_eq!(response.exit_code, 0, "{response:?}");
        }

        let pause = PauseLookup::default();
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(pause.clone()))
            .unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let initial_path = scratch.path().join("initial");
        fs::create_dir(&initial_path).unwrap();
        let config = crate::MountConfig {
            encryption: None,
            backing_dir: scratch.path().join("store"),
            mountpoint: initial_path.clone(),
            pool_name: Some("tidefs".into()),
            pool_uuid: Some([0x54; 16]),
            pool_redundancy_policy: Default::default(),
            foreground: true,
            debug: false,
            read_only: false,
            rebuild_only: false,
            writeback_cache: false,
            coherency_profile: CoherencyProfile::Strict,
            block_devices: None,
            import_owner: None,
            dataset_path: Some("root".into()),
            snapshot_name: None,
            mount_authority: crate::MountAuthority::standalone(),
            runtime: crate::MountRuntimeOptions {
                content_capacity_bytes: Some(32 * 1024 * 1024),
                root_authentication_key: Some(
                    tidefs_local_filesystem::RootAuthenticationKey::demo_key(),
                ),
                ..Default::default()
            },
        };
        let started = crate::start_mount(&config, None, None, true, true, false)
            .unwrap_or_else(|error| panic!("start mounted test owner: {}", error.reason));
        let owner = started.live_owner.as_ref().unwrap();
        let scheduler = started.background_scheduler.as_ref().unwrap();
        let witness = b"active dispatch across root replacement";
        {
            let mut file = fs::File::create(initial_path.join("witness")).unwrap();
            file.write_all(witness).unwrap();
            file.sync_all().unwrap();
        }

        let mut path = initial_path;
        for (replacement, read_only) in
            [("initial", false), ("read-only", true), ("writable", false)]
        {
            if replacement != "initial" {
                request(owner, LivePoolAdminCommand::FilesystemUnmount, None, false);
                scheduler
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .register(Box::new(OneTick(true)));
                assert_eq!(
                    offer_tick(scheduler),
                    1,
                    "detached root must not leave stale demand"
                );
                path = scratch.path().join(replacement);
                fs::create_dir(&path).unwrap();
                request(
                    owner,
                    LivePoolAdminCommand::FilesystemMount,
                    Some(&path),
                    read_only,
                );
                assert_eq!(fs::read(path.join("witness")).unwrap(), witness);
            }
            scheduler
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .register(Box::new(OneTick(true)));

            // Hold one real lookup inside dispatch, without touching the demand signal.
            let (entered, observed) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            *pause.0.lock().unwrap() = Some(LookupGate { entered, resume });
            let missing = path.join("fresh-miss");
            let client = thread::spawn(move || fs::metadata(missing));
            let entered = observed.recv_timeout(Duration::from_secs(5));
            let during = offer_tick(scheduler);
            let _ = release.send(());
            let error = client.join().unwrap().unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
            entered.expect("kernel request did not reach lookup dispatch");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut after = offer_tick(scheduler);
            while after == 0 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
                after = offer_tick(scheduler);
            }
            eprintln!("{replacement}: ticks during callback={during}, after callback={after}");
            assert_eq!((during, after), (0, 1), "{replacement} root");
        }
        owner.drain_carriers().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_mount_registry_refusal_matches_the_requested_pool_operation() {
        use crate::fuse_vfs_adapter::FuseVfsAdapter;
        use tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem;
        use tidefs_local_filesystem::{PoolDatasetOwner, RootAuthenticationKey};

        let directory = tempfile::tempdir().unwrap();
        let owner = SharedPoolDatasetOwner::new(
            PoolDatasetOwner::open_with_root_authentication_key(
                directory.path(),
                tidefs_local_object_store::StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            )
            .unwrap(),
        );
        let adapter = FuseVfsAdapter::new(Box::new(VfsLocalFileSystem::from_shared_filesystem(
            owner.clone(),
        )))
        .unwrap();
        let completion =
            PoolExportCompletion::for_fuse_mount(None, &owner, None, false, None).unwrap();
        let admin = LiveOwnerAdmin::Fuse {
            engine: adapter.engine_handle(),
            dataset_replacement: adapter.dataset_replacement_handle(),
            cache_host_admission: owner.read_cache_budget().0.mounted_read_cache_host_admission(),
            pool_owner: owner,
            #[cfg(feature = "block-volume")]
            local_shutdown_needs_safe_stop: true,
        };
        let mut manifest = manifest();
        manifest.mountpoint.clear();
        let shutdown = Arc::new(AtomicBool::new(false));
        let held = completion.state.secondary.as_ref().unwrap().lock().unwrap();
        for command in [
            LivePoolAdminCommand::PoolImport,
            LivePoolAdminCommand::PoolStatus,
        ] {
            let (_, operation) = command.parts();
            let mut request = LivePoolAdminRequest::new(command, &manifest.pool_name);
            request.output = LivePoolAdminOutput::MachineJson;
            if command == LivePoolAdminCommand::PoolImport {
                request
                    .args
                    .0
                    .insert("no_mount".into(), LivePoolAdminArg::Bool(true));
            }
            let response = dispatch_request(
                request,
                &manifest,
                &admin,
                #[cfg(feature = "block-volume")]
                &Arc::new(BlockExportState::new(None)),
                #[cfg(feature = "block-volume")]
                None,
                &completion,
                &shutdown,
            );
            assert_eq!(response.exit_code, 1);
            let LivePoolAdminResponseBody::Error {
                machine_json: Some(body),
                ..
            } = response.body
            else {
                panic!("expected a structured refusal for {operation}");
            };
            let kind: LivePoolAdminErrorKind = serde_json::from_str(&body).unwrap();
            assert_eq!(kind, LivePoolAdminError::owner_busy("pool", operation).kind);
        }
        let dispatch = |cache_only: bool, activity_only: Option<LivePoolAdminArg>| {
            let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolStatus, &manifest.pool_name);
            request.output = LivePoolAdminOutput::MachineJson;
            if cache_only {
                request.args.0.insert("cache_only".into(), LivePoolAdminArg::Bool(true));
            }
            if let Some(activity_only) = activity_only {
                request.args.0.insert("activity_only".into(), activity_only);
            }
            dispatch_request(
                request, &manifest, &admin,
                #[cfg(feature = "block-volume")]
                &Arc::new(BlockExportState::new(None)),
                #[cfg(feature = "block-volume")]
                None,
                &completion, &shutdown,
            )
        };
        let refused = dispatch(true, None);
        assert_eq!(refused.exit_code, 1);
        let LivePoolAdminResponseBody::Error { machine_json: Some(body), .. } = refused.body else {
            panic!("expected a structured cache-only refusal");
        };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["kind"], "owner_busy");
        let LivePoolAdminResponseBody::Error { machine_json: Some(body), .. } =
            dispatch(true, Some(LivePoolAdminArg::Bool(true))).body else {
                panic!("expected a structured activity-only refusal");
            };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["kind"], "owner_busy");
        let malformed = dispatch(true, Some(LivePoolAdminArg::String("true".into())));
        assert_eq!(malformed.exit_code, 2);
        let LivePoolAdminResponseBody::Error { machine_json: Some(body), .. } = malformed.body else {
            panic!("expected a structured refusal for a non-boolean flag");
        };
        assert_eq!(serde_json::from_str::<LivePoolAdminErrorKind>(&body).unwrap(), LivePoolAdminErrorKind::Malformed);
        drop(held);

        let LiveOwnerAdmin::Fuse { pool_owner, .. } = &admin else { unreachable!() };
        let dataset = tidefs_cache_core::BudgetPartitionKey::from_bytes([3; 16]);
        let budget = pool_owner.read_cache_budget().0;
        let _charge = budget.admit_buffered_manifest(dataset, 220).unwrap();
        let _turn = pool_owner.borrow_mut();
        assert_eq!(dispatch(false, None).exit_code, 1);
        let sampled = dispatch(true, None);
        assert_eq!(sampled.exit_code, 0);
        let LivePoolAdminResponseBody::MachineJson(body) = sampled.body else {
            panic!("expected cache-only JSON under a held data turn");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["cache_only"], true);
        assert_eq!(value["pool_uuid"], manifest.pool_uuid);
        assert_eq!(value["mounted_read_cache"]["import_id"], json!(manifest.cache_import_id));
        assert_eq!(value["mounted_read_cache"]["activity"]["hits"], 0);
        assert_eq!(value["mounted_read_cache"]["retired_activity"]["hits"], 0);
        assert!(value.get("mounted_inode_cache").is_none());
        assert!(value.get("mounted_getattr_cache").is_none());
        assert_eq!(value["mounted_read_cache"]["buffered_manifest_bytes"], 220);
        assert_eq!(value["mounted_read_cache"]["datasets"][0]["buffered_manifest_bytes"], 220);
        assert_eq!(value["mounted_read_cache"]["datasets"][0]["dataset_id"], dataset.to_string());

        let LivePoolAdminResponseBody::MachineJson(body) =
            dispatch(true, Some(LivePoolAdminArg::Bool(true))).body else {
                panic!("expected activity-only JSON under a held data turn");
            };
        let counters: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(counters["activity_only"], true);
        let cache = &value["mounted_read_cache"];
        assert_eq!(counters["mounted_read_cache"], json!({
            "import_id": cache["import_id"], "sampling": cache["sampling"], "activity": cache["activity"],
            "retired_activity": cache["retired_activity"],
        }));

        let attrs = &counters["mounted_getattr_cache"];
        assert_eq!(attrs["activity"]["hits"], 0);
        assert_eq!(
            attrs["sampling"],
            json!({
                "sampled_mounts": 0, "unavailable_mounts": 0, "busy_mounts": 0, "retired_activity_complete": true,
            })
        );

        let _cache = adapter.page_cache.lock().unwrap();
        let partial = pool_read_cache_status(&manifest, &admin, false, None);
        assert_eq!(partial.exit_code, 0);
        let LivePoolAdminResponseBody::MachineJson(body) = partial.body else {
            panic!("expected a report with incomplete coverage");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let cache = &value["mounted_read_cache"];
        assert_eq!(cache["import_id"], json!(manifest.cache_import_id));
        assert_eq!(cache["sampling"]["unavailable_mounts"], 1);
        assert_eq!(cache["sampling"]["busy_mounts"], 1);
        assert_eq!(cache["activity"], serde_json::Value::Null);
        assert_eq!(cache["retained_bytes"], 220);
        assert_eq!(cache["buffered_manifest_bytes"], 220);

        let partial = pool_read_cache_status(&manifest, &admin, true, None);
        let LivePoolAdminResponseBody::MachineJson(body) = partial.body else {
            panic!("expected an incomplete activity-only report");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["mounted_read_cache"]["activity"], serde_json::Value::Null);
        assert_eq!(value["mounted_read_cache"]["sampling"]["unavailable_mounts"], 1);
        assert_eq!(value["mounted_read_cache"]["sampling"]["busy_mounts"], 1);
        assert_eq!(
            value["mounted_getattr_cache"]["activity"],
            attrs["activity"]
        );
        assert_eq!(
            value["mounted_getattr_cache"]["sampling"],
            json!({
                "sampled_mounts": 1, "unavailable_mounts": 0, "busy_mounts": 0, "retired_activity_complete": true,
            })
        );

        let mount = adapter.dataset_replacement_handle();
        let mut report = MountedCacheReport::empty();
        report.sample_read(&mount);
        report.sample_read(&mount);
        drop(_cache);
        report.sample_read(&mount);
        assert!(report.reads.is_none());
        assert_eq!(
            json!(report.read_sampling),
            json!({
                "sampled_mounts": 1, "unavailable_mounts": 2, "busy_mounts": 2, "retired_activity_complete": true,
            })
        );
        let mut next = MountedCacheReport::empty();
        next.sample_read(&mount);
        assert!(next.reads.is_some());
        assert_eq!(next.read_sampling.sampled_mounts, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn activity_only_reports_retired_reads_independently_of_live_coverage() {
        let mut closed = crate::read_cache::ReadCache::new(1);
        closed.insert(9, b"retired", 1);
        let retired = closed.sample().activity;
        let mut report = MountedCacheActivity::new(Some(retired), None);
        let idle = report.reads_json(None);
        assert_eq!(idle["activity"], idle["retired_activity"]);
        assert_eq!(idle["retired_activity"]["fills"], 1);
        report.reads.include(Err(CacheSampleError::Busy), ReadCacheStats::plus);
        let busy = report.reads_json(None);
        assert!(busy["activity"].is_null());
        assert_eq!(busy["retired_activity"], idle["retired_activity"]);
        assert_eq!(busy["sampling"]["busy_mounts"], 1);
        let unknown = MountedCacheActivity::new(None, None).reads_json(None);
        assert!(unknown["retired_activity"].is_null());
        assert!(unknown["activity"].is_null());
        assert_eq!(unknown["sampling"]["retired_activity_complete"], false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn activity_only_preserves_coverage_without_partial_sums() {
        let reads = ReadCacheStats::default();
        let attrs = GetattrActivity::default();
        for retirement in [None, Some(attrs)] {
            let mut report = MountedCacheActivity::new(Some(reads), retirement);
            report.attrs.include(Ok(attrs), GetattrActivity::plus);
            assert_eq!(report.attrs.activity, retirement);
            report.reads.include(Ok(reads), ReadCacheStats::plus);
            report
                .attrs
                .include(Err(CacheSampleError::Busy), GetattrActivity::plus);
            report.attrs.include(Ok(attrs), GetattrActivity::plus);
            assert_eq!(report.attrs.activity, None);
            assert_eq!(report.attrs.sampling.sampled_mounts, 2);
            assert_eq!(report.attrs.sampling.unavailable_mounts, 1);
            assert_eq!(report.attrs.sampling.busy_mounts, 1);
            assert_eq!(report.attrs.sampling.retired_activity_complete, retirement.is_some());
            assert_eq!(report.reads.activity, Some(reads));
            assert_eq!(report.reads.sampling.sampled_mounts, 1);
        }
    }

    #[test]
    fn read_cache_sampling_counts_survivors_without_reporting_partial_totals() {
        let mut report = MountedCacheReport::empty();
        let mut closed = crate::read_cache::ReadCache::new(4);
        closed.insert(9, b"retired", 1);
        let retired = closed.sample().activity;
        assert_eq!(json!(retired)["fills"], 1);
        report.include_retired_reads(Some(retired));
        report.include_read(Ok(ReadCacheSample::default()));
        assert!(report.reads.is_some());
        report.include_read(Err(CacheSampleError::Poisoned));
        report.include_read(Ok(ReadCacheSample::default()));
        assert!(report.reads.is_none());
        assert!(report.attrs.is_some());
        assert_eq!(
            json!(report.read_sampling),
            json!({
                "sampled_mounts": 2, "unavailable_mounts": 1, "busy_mounts": 0, "retired_activity_complete": true,
            })
        );
        let report_json = read_cache_status_json(None, Some(&report), 1024, 4096, 2048, &[], None);
        assert!(report_json["import_id"].is_null());
        assert_eq!(report_json["retained_bytes"], 1024);
        assert_eq!(report_json["retired_activity"], json!(retired));
        for field in ["activity", "residency", "history", "uncharged_activity", "uncharged_history"] {
            assert_eq!(report_json[field], serde_json::Value::Null);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_retirement_preserves_live_read_cache_gauges() {
        use crate::read_cache::ReadCache;
        use tidefs_cache_core::{BudgetPartitionKey, governor::Governor};

        let budget = Governor::mounted_read_cache();
        let dataset = BudgetPartitionKey::from_bytes([3; 16]);
        let mut mount = ReadCache::new(4);
        assert!(mount.set_budget(budget.clone(), dataset));
        mount.insert(9, b"live", 1);
        let charges = budget.mounted_read_cache_charges();
        assert!(charges.used > 0);
        let mut report = MountedCacheReport::empty();
        report.include_retired_reads(None);
        let view = |report: &MountedCacheReport| read_cache_status_json(
            Some("scope"), Some(report), charges.used, charges.limit, charges.dataset_limit,
            &charges.datasets, None,
        );
        let empty = read_cache_status_json(Some("scope"), Some(&report), 0, charges.limit, charges.dataset_limit, &[], None);
        assert_eq!(empty["import_id"], "scope");
        assert!(empty["activity"].is_null());
        assert!(empty.get("retired_activity").unwrap().is_null());
        assert_eq!(empty["residency"]["whole_files"], 0);
        assert_eq!(empty["idle_datasets"], json!([]));

        let warm = mount.sample();
        report.include_read(Ok(warm));
        let cold = BudgetPartitionKey::from_bytes([4; 16]);
        let mut idle = ReadCache::new(4);
        assert!(idle.set_budget(budget.clone(), cold));
        report.include_read(Ok(idle.sample()));
        let live = view(&report);
        assert_eq!(
            live["sampling"],
            json!({
                "sampled_mounts": 2, "unavailable_mounts": 0, "busy_mounts": 0, "retired_activity_complete": false,
            })
        );
        assert!(live["activity"].is_null());
        assert_eq!(live["residency"]["whole_files"], 1);
        assert_eq!(live["residency"]["whole_file_bytes"], 4);
        assert_eq!(live["history"]["pending_fills"], 0);
        assert_eq!(live["datasets"][0]["dataset_id"], dataset.to_string());
        assert_eq!(live["datasets"][0]["mount_activity"]["fills"], 1);
        assert_eq!(live["datasets"][0]["mount_residency"], live["residency"]);
        let warm_history = json!(warm.history);
        assert_eq!(live["datasets"][0]["mount_history"], warm_history);
        let capacity = warm_history["summary_capacity"].as_u64().unwrap();
        assert_eq!(live["history"]["summary_capacity"], 2 * capacity);
        assert_eq!(live["idle_datasets"], json!([cold.to_string()]));

        report.include_read(Err(CacheSampleError::Poisoned));
        let incomplete = view(&report);
        for field in ["activity", "residency", "history", "uncharged_activity", "uncharged_history", "idle_datasets"] {
            assert!(incomplete[field].is_null(), "{field}");
        }
        assert!(incomplete["datasets"][0]["mount_activity"].is_null());
        assert_eq!(incomplete["retained_bytes"], live["retained_bytes"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn getattr_sampling_counts_all_mounts_and_does_not_hide_payload_totals() {
        let mut report = MountedCacheReport::empty();
        report.include_retired_attrs(Some(GetattrActivity::default()));
        report.include_attr(Ok(GetattrSample::default()));
        assert!(report.attrs.is_some());
        report.include_attr(Err(CacheSampleError::Poisoned));
        report.include_attr(Ok(GetattrSample::default()));
        assert!(report.attrs.is_none());
        assert!(report.reads.is_some());
        assert_eq!(
            json!(report.attr_sampling),
            json!({
                "sampled_mounts": 2, "unavailable_mounts": 1, "busy_mounts": 0, "retired_activity_complete": true,
            })
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn getattr_gauge_survives_missing_retirement() {
        use crate::{getattr_cache::GetattrCache, workers_meta::FuseAttrOut};

        let mut cache = GetattrCache::default();
        let now = Instant::now();
        cache.insert(9, FuseAttrOut::default(), Duration::from_secs(1), now);
        assert!(cache.get(9, now).is_some());
        let observation = cache.sample();
        let mut report = MountedCacheReport::empty();
        report.include_retired_attrs(Some(observation.activity));
        report.include_attr(Ok(observation));
        let before = json!(report.pool_getattr_sample());
        assert_eq!(before["activity"]["hits"], 2);
        assert_eq!(before["activity"]["fills"], 2);
        assert_eq!(before["entries"], 1);
        assert!(before["table_bytes"].as_u64().unwrap() > 0);

        report.include_retired_attrs(None);
        assert!(report.pool_getattr_sample().is_none());
        let residency = report.attrs.unwrap().residency();
        assert_eq!(
            json!(residency),
            json!({"entries": before["entries"], "table_bytes": before["table_bytes"]})
        );
        assert_eq!(
            residency.to_string(),
            format!("entries=1 table_bytes={}", before["table_bytes"])
        );
        assert_eq!(
            json!(report.attr_sampling),
            json!({
                "sampled_mounts": 1, "unavailable_mounts": 0, "busy_mounts": 0, "retired_activity_complete": false,
            })
        );

        report.include_attr(Err(CacheSampleError::Poisoned));
        assert!(report.attrs.is_none());
        assert!(report.pool_getattr_sample().is_none());
        assert!(report.reads.is_some());
    }

    #[test]
    fn manifest_writer_preserves_the_published_record_when_replacement_is_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("owner.json");
        let mut record = manifest();
        let encoded_len = serde_json::to_vec_pretty(&record).unwrap().len();
        record.backing_dir.push_str(&"x".repeat(MAX_LIVE_OWNER_MANIFEST_BYTES - encoded_len));
        write_manifest(&path, &record, || Ok(())).unwrap();
        let published = fs::read(&path).unwrap();
        assert_eq!(published.len(), MAX_LIVE_OWNER_MANIFEST_BYTES);

        record.backing_dir.push('x');
        let error = write_manifest(&path, &record, || Ok(())).unwrap_err();
        assert!(error.contains("exceeds 65536 bytes"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), published);
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn live_pool_status_reports_physical_capacity_and_exact_degraded_member_identity() {
        let topology = PoolTopologyStatus {
            health: PoolHealth::Degraded,
            read_only: true,
            expected_members: 2,
            present_members: 1,
            missing_members: 1,
            members: vec![
                PoolMemberStatus {
                    device_index: 0,
                    device_guid: [0x11; 16],
                    runtime_locator: None,
                    present: false,
                    operational_state: None,
                },
                PoolMemberStatus {
                    device_index: 1,
                    device_guid: [0x22; 16],
                    runtime_locator: Some(PathBuf::from("/dev/tidefs-member-1")),
                    present: true,
                    operational_state: Some(DeviceState::Online),
                },
            ],
        };
        let statfs =
            tidefs_types_vfs_core::StatFs::new(4096, 4096, 1024, 768, 768, 10, 9, 255, 0, 0);
        let physical_capacity = PoolStatusPhysicalCapacity {
            total_bytes: 16 * 1024 * 1024,
            used_bytes: 4 * 1024 * 1024,
            available_bytes: 12 * 1024 * 1024,
            object_count: 42,
        };

        let text = pool_status_text(
            &manifest(),
            ByteUnits::Raw,
            Some(Ok(&statfs)),
            Ok(&physical_capacity),
            &topology,
            "ReadOnly",
        );

        assert!(text.contains("health:      Degraded"));
        assert!(text.contains("access:      ReadOnly"));
        assert!(text.contains("owner metadata dir: /var/lib/tidefs/tank"));
        assert!(!text.contains("backing dir:"));
        assert!(text.contains("members:     expected=2 present=1 missing=1"));
        assert!(text
            .contains("physical bytes: total=16777216 used=4194304 available=12582912 objects=42"));
        assert!(text.contains("carrier statfs blocks: total=1024 free=768 avail=768"));
        assert!(text.contains("carrier statfs files: total=10 free=9"));
        assert!(text.contains("member 0:   11111111111111111111111111111111 Missing locator=- state=-"));
        assert!(text.contains(
            "member 1:   22222222222222222222222222222222 Present locator=/dev/tidefs-member-1 state=Online"
        ));

        let missing_json = pool_member_status_json(&topology.members[0]);
        assert_eq!(missing_json["runtime_locator"], serde_json::Value::Null);
        assert_eq!(missing_json["presence"], "Missing");
        assert_eq!(missing_json["operational_state"], serde_json::Value::Null);
        let present_json = pool_member_status_json(&topology.members[1]);
        assert_eq!(present_json["runtime_locator"], "/dev/tidefs-member-1");
        assert_eq!(present_json["presence"], "Present");
        assert_eq!(present_json["operational_state"], "Online");

        let value = pool_status_json(
            &manifest(),
            Some(Ok(&statfs)),
            Ok(&physical_capacity),
            &topology,
            "ReadOnly",
        );
        assert_eq!(value["physical_capacity"]["total_bytes"], 16 * 1024 * 1024);
        assert_eq!(value["physical_capacity"]["used_bytes"], 4 * 1024 * 1024);
        assert_eq!(
            value["physical_capacity"]["available_bytes"],
            12 * 1024 * 1024
        );
        assert_eq!(value["physical_capacity"]["object_count"], 42);
        assert_eq!(value["carrier_statfs"]["total_blocks"], 1024);
        assert!(value.get("statfs").is_none());

        let unavailable = pool_status_json(
            &manifest(),
            Some(Ok(&statfs)),
            Err("capacity geometry invalid"),
            &topology,
            "ReadOnly",
        );
        assert_eq!(unavailable["physical_capacity"], serde_json::Value::Null);
        assert_eq!(
            unavailable["physical_capacity_error"],
            "capacity geometry invalid"
        );
        assert_eq!(unavailable["carrier_statfs"]["total_blocks"], 1024);
        assert_eq!(unavailable["members_missing"], 1);
        let text = pool_status_text(
            &manifest(),
            ByteUnits::Raw,
            Some(Ok(&statfs)),
            Err("capacity geometry invalid"),
            &topology,
            "ReadOnly",
        );
        assert!(text.contains("physical bytes: unavailable (capacity geometry invalid)"));
        assert!(text.contains("carrier statfs blocks: total=1024 free=768 avail=768"));

        let block_value =
            pool_status_json(&manifest(), None, Ok(&physical_capacity), &topology, "ReadOnly");
        assert_eq!(block_value["carrier_statfs"], serde_json::Value::Null);
        assert_eq!(block_value["carrier_statfs_error"], serde_json::Value::Null);
        let block_text = pool_status_text(
            &manifest(),
            ByteUnits::Raw,
            None,
            Ok(&physical_capacity),
            &topology,
            "ReadOnly",
        );
        assert!(!block_text.contains("carrier statfs"));
    }

    #[test]
    fn pool_status_access_distinguishes_a_fence_from_read_only_import() {
        assert_eq!(pool_status_access(false, false), "ReadWrite");
        assert_eq!(pool_status_access(true, false), "ReadOnly");
        assert_eq!(pool_status_access(false, true), "ReopenRequired");
        assert_eq!(pool_status_access(true, true), "ReopenRequired");
    }

    #[test]
    fn request_uuid_validation_accepts_matching_uuid() {
        let manifest = manifest();

        assert!(
            validate_requested_pool_uuid(Some("0123456789ABCDEFFEDCBA9876543210"), &manifest)
                .is_ok()
        );
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn block_attach_args_require_named_volume_and_decode_geometry() {
        let args = LivePoolAdminArgs(
            [
                (
                    "volume".to_string(),
                    LivePoolAdminArg::String("vol".to_string()),
                ),
                ("nr_hw_queues".to_string(), LivePoolAdminArg::U64(2)),
                ("queue_depth".to_string(), LivePoolAdminArg::U64(128)),
                ("drain_deadline_secs".to_string(), LivePoolAdminArg::U64(45)),
            ]
            .into_iter()
            .collect(),
        );

        assert_eq!(
            block_attach_request_args(&args).expect("decode block attach arguments"),
            ("vol", 2, 128, 45)
        );
        assert!(block_attach_request_args(&LivePoolAdminArgs::default()).is_err());
        let mut args = args;
        for deadline in [0, 301, u64::MAX] {
            args.0.insert("drain_deadline_secs".into(), LivePoolAdminArg::U64(deadline));
            assert!(block_attach_request_args(&args).is_err());
        }
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn stopping_active_block_export_sets_its_shutdown_flag() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let active = Arc::new(BlockExportState::new(Some(ActiveBlockExport {
            volume: "vol".to_string(),
            shutdown: Arc::clone(&shutdown),
        })));

        stop_active_block_exports(&active);

        assert!(shutdown.load(Ordering::Acquire));
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn volume_mutation_admission_refuses_active_target() {
        let active = Arc::new(BlockExportState::new(Some(ActiveBlockExport {
            volume: "vol".to_string(),
            shutdown: Arc::new(AtomicBool::new(false)),
        })));
        let active = active.state.lock().unwrap();
        let error = ensure_volume_mutation_allowed(&active.active, "vol").unwrap_err();
        assert!(error.contains("actively exported"));
        assert!(error.contains("close the block export"));
        assert!(ensure_volume_mutation_allowed(&active.active, "other").is_ok());
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn volume_mutation_admission_stays_locked_through_delegation() {
        let active = Arc::new(BlockExportState::new(None));

        with_volume_mutation_admission(&active, &["vol"], || {
            assert!(matches!(
                active.state.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
        })
        .unwrap();

        assert!(active.state.try_lock().is_ok());
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn standalone_block_admin_refuses_non_volume_type_and_filesystem_catalog_entry() {
        use std::fs::OpenOptions;

        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, DatasetType, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device.img");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&device)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        let mut runtime = PoolRuntime::open_block_devices(
            &dir.path().join("metadata"),
            std::slice::from_ref(&device),
            "tank",
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        runtime
            .create_volume(
                "vol",
                DatasetId::from_bytes([7; 16]),
                4 * 1024 * 1024,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        runtime
            .create_dataset_with_root(
                "fs",
                DatasetId::from_bytes([8; 16]),
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        let pool_uuid = hex_uuid(&runtime.pool().pool_guid());
        let runtime = Arc::new(
            tidefs_block_volume_adapter_daemon::storage_backend::StandalonePoolRuntime::new(runtime),
        );

        let mut property = LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetGet, "not-serving-pool");
        property.output = LivePoolAdminOutput::MachineJson;
        property.args = LivePoolAdminArgs([
            ("name".into(), LivePoolAdminArg::String("vol".into())),
            ("type".into(), LivePoolAdminArg::String("volume".into())),
            ("property".into(), LivePoolAdminArg::String("space.capacity".into())),
        ].into_iter().collect());
        let response = standalone_block_admin_request(&property, &runtime);
        let LivePoolAdminResponseBody::MachineJson(value) = response.body else {
            panic!("expected a volume property response: {response:?}");
        };
        let value: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(value["value"], 4 * 1024 * 1024);
        assert_eq!(value["readonly"], true);
        assert_eq!(value["pool_uuid"], pool_uuid);
        assert_eq!(value["pool_name"], "tank");
        assert_eq!(value["name"], "vol");
        property.args.0.insert("name".into(), LivePoolAdminArg::String("fs".into()));
        assert_eq!(standalone_block_admin_request(&property, &runtime).exit_code, 1);
        property.command = LivePoolAdminCommand::PoolGet;
        property.args.0.remove("name");
        property.args.0.remove("type");
        let response = standalone_block_admin_request(&property, &runtime);
        assert_eq!(response.exit_code, 0);
        let LivePoolAdminResponseBody::MachineJson(value) = response.body else {
            panic!("expected a Pool property response: {response:?}");
        };
        let value: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(value["pool_uuid"], pool_uuid);
        assert_eq!(value["pool_name"], "tank");

        let mut filesystem_resize =
            LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetResize, "tank");
        filesystem_resize.args = LivePoolAdminArgs(
            [
                ("name".to_string(), LivePoolAdminArg::String("vol".into())),
                (
                    "type".to_string(),
                    LivePoolAdminArg::String("filesystem".into()),
                ),
                ("size".to_string(), LivePoolAdminArg::U64(8 * 1024 * 1024)),
            ]
            .into_iter()
            .collect(),
        );
        let response = standalone_block_admin_request(&filesystem_resize, &runtime);
        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
            panic!("filesystem resize should be refused");
        };
        assert!(message.contains("serves volumes, not filesystem objects"));

        let mut filesystem_destroy =
            LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetDestroy, "tank");
        filesystem_destroy.args = LivePoolAdminArgs(
            [
                ("name".to_string(), LivePoolAdminArg::String("fs".into())),
                (
                    "type".to_string(),
                    LivePoolAdminArg::String("volume".into()),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let response = standalone_block_admin_request(&filesystem_destroy, &runtime);
        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
            panic!("filesystem catalog entry should be refused");
        };
        assert!(message.contains("is a filesystem, not a volume"));

        let runtime = runtime.lock().unwrap();
        assert!(runtime.dataset_catalog().contains("fs"));
        assert_eq!(
            runtime
                .open_volume("vol")
                .unwrap()
                .geometry()
                .capacity_bytes,
            4 * 1024 * 1024
        );
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn standalone_block_resize_reports_the_open_pool_and_new_geometry() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("member.img");
        fs::File::create(&device).unwrap().set_len(64 << 20).unwrap();
        let mut runtime = tidefs_pool_runtime::PoolRuntime::open_block_devices(
            dir.path(), &[device], "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        runtime.create_volume("vol", DatasetId::from_bytes([7; 16]), 4 << 20,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let pool_uuid = hex_uuid(&runtime.pool().pool_guid());
        let runtime = Arc::new(tidefs_block_volume_adapter_daemon::storage_backend::StandalonePoolRuntime::new(runtime));
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetResize, "not-serving-pool");
        request.output = LivePoolAdminOutput::MachineJson;
        request.args = LivePoolAdminArgs([
            ("name".into(), LivePoolAdminArg::String("vol".into())),
            ("type".into(), LivePoolAdminArg::String("volume".into())),
            ("size".into(), LivePoolAdminArg::U64(8 << 20)),
        ].into_iter().collect());
        let response = standalone_block_admin_request(&request, &runtime);
        assert_eq!(response.exit_code, 0, "{response:?}");
        let LivePoolAdminResponseBody::MachineJson(body) = response.body else {
            panic!("expected a volume resize receipt: {response:?}");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["pool_name"], "tank", "{value}");
        assert_eq!(value["pool_uuid"], pool_uuid, "{value}");
        assert_eq!(value["name"], "vol", "{value}");
        assert_eq!(value["size"], 8 << 20, "{value}");
        assert_eq!(value["block_size"], 4096, "{value}");
        assert_eq!(runtime.lock().unwrap().open_volume("vol").unwrap().geometry().capacity_bytes, 8 << 20);
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn standalone_block_destroy_reports_the_open_pool_and_logical_removal() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("member.img");
        fs::File::create(&device).unwrap().set_len(64 << 20).unwrap();
        let mut runtime = PoolRuntime::open_block_devices(
            dir.path(), &[device], "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        let id = DatasetId::from_bytes([7; 16]);
        runtime.create_volume("vol", id, 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let pool_uuid = hex_uuid(&runtime.pool().pool_guid());
        let runtime = Arc::new(tidefs_block_volume_adapter_daemon::storage_backend::StandalonePoolRuntime::new(runtime));
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetDestroy, "tank");
        request.output = LivePoolAdminOutput::MachineJson;
        request.args = LivePoolAdminArgs([
            ("name".into(), LivePoolAdminArg::String("vol".into())),
            ("type".into(), LivePoolAdminArg::String("volume".into())),
        ].into_iter().collect());
        let response = standalone_block_admin_request(&request, &runtime);
        assert_eq!(response.exit_code, 0, "{response:?}");
        let LivePoolAdminResponseBody::MachineJson(body) = response.body else {
            panic!("expected a volume destroy receipt: {response:?}");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["pool_name"], "tank", "{value}");
        assert_eq!(value["pool_uuid"], pool_uuid, "{value}");
        assert_eq!(value["id"], id.to_string(), "{value}");
        assert_eq!(value["destroyed_entries"], 1, "{value}");
        assert_eq!(value["reclaim"]["secure_erasure"], false, "{value}");
        assert!(!runtime.lock().unwrap().dataset_catalog().contains("vol"));
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn standalone_block_owner_routes_volume_clone_and_snapshot_to_active_export_admission() {
        use std::fs::OpenOptions;

        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, DatasetType, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device.img");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&device)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        let mut runtime = PoolRuntime::open_block_devices(
            &dir.path().join("metadata"),
            std::slice::from_ref(&device),
            "tank",
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        runtime
            .create_volume(
                "vol",
                DatasetId::from_bytes([7; 16]),
                4 * 1024 * 1024,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        runtime
            .create_dataset_with_root(
                "fs",
                DatasetId::from_bytes([8; 16]),
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        runtime.create_volume_snapshot("vol@seed").unwrap();
        let runtime = Arc::new(
            tidefs_block_volume_adapter_daemon::storage_backend::StandalonePoolRuntime::new(runtime),
        );
        let shutdown = Arc::new(AtomicBool::new(false));
        let runtime_dir = dir.path().join("runtime");
        let owner = start_block_owner(
            LiveOwnerConfig {
                pool_name: "tank".to_string(),
                pool_uuid: [9; 16],
                backing_dir: dir.path().join("metadata"),
                mountpoint: PathBuf::from("ublk:vol"),
                runtime_dir: runtime_dir.clone(),
                read_only: false,
                rebuild_only: false,
            },
            Arc::clone(&runtime),
            "vol".to_string(),
            Arc::clone(&shutdown),
            std::sync::mpsc::channel().0,
            None,
            #[cfg(target_os = "linux")]
            None,
        )
        .unwrap();

        let manifest: LiveOwnerManifest =
            serde_json::from_slice(&fs::read(runtime_dir.join("owner.json")).unwrap()).unwrap();
        assert_eq!(manifest.owner_kind, "ublk");

        for (command, args) in [
            (
                LivePoolAdminCommand::DatasetResize,
                [
                    ("name".to_string(), LivePoolAdminArg::String("vol".into())),
                    (
                        "type".to_string(),
                        LivePoolAdminArg::String("volume".into()),
                    ),
                    ("size".to_string(), LivePoolAdminArg::U64(8 * 1024 * 1024)),
                ]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::DatasetRename,
                [
                    (
                        "type".to_string(),
                        LivePoolAdminArg::String("volume".into()),
                    ),
                    (
                        "old_name".to_string(),
                        LivePoolAdminArg::String("vol".into()),
                    ),
                    (
                        "new_name".to_string(),
                        LivePoolAdminArg::String("renamed".into()),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::DatasetDestroy,
                [
                    ("name".to_string(), LivePoolAdminArg::String("vol".into())),
                    (
                        "type".to_string(),
                        LivePoolAdminArg::String("volume".into()),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotCreate,
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String("vol@before".into()),
                )]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotCloneCreate,
                [
                    (
                        "clone".to_string(),
                        LivePoolAdminArg::String("clone".into()),
                    ),
                    (
                        "source".to_string(),
                        LivePoolAdminArg::String("vol@before".into()),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotCloneDelete,
                [("clone".to_string(), LivePoolAdminArg::String("vol".into()))]
                    .into_iter()
                    .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotClonePromote,
                [("clone".to_string(), LivePoolAdminArg::String("vol".into()))]
                    .into_iter()
                    .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotRollback,
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String("vol@before".into()),
                )]
                .into_iter()
                .collect(),
            ),
            (
                LivePoolAdminCommand::SnapshotDestroy,
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String("vol@before".into()),
                )]
                .into_iter()
                .collect(),
            ),
        ] {
            let mut stream = UnixStream::connect(runtime_dir.join("owner.sock")).unwrap();
            let mut request = LivePoolAdminRequest::new(command, "tank");
            request.args = LivePoolAdminArgs(args);
            writeln!(stream, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut response = String::new();
            BufReader::new(stream).read_line(&mut response).unwrap();
            let response: LivePoolAdminResponse = serde_json::from_str(&response).unwrap();
            assert_eq!(response.exit_code, 1);
            let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
                panic!("active export should refuse the mutation");
            };
            assert!(message.contains("actively exported"), "{message}");
        }

        for (target, expected) in [
            ("fs@before", "is not mounted by this live owner"),
            (
                "missing@before",
                "does not exist in the canonical Pool catalog",
            ),
            (
                "vol@seed@nested",
                "is itself a snapshot, not a filesystem or volume",
            ),
        ] {
            let mut stream = UnixStream::connect(runtime_dir.join("owner.sock")).unwrap();
            let mut request =
                LivePoolAdminRequest::new(LivePoolAdminCommand::SnapshotCreate, "tank");
            request.args = LivePoolAdminArgs(
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String(target.to_string()),
                )]
                .into_iter()
                .collect(),
            );
            writeln!(stream, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut response = String::new();
            BufReader::new(stream).read_line(&mut response).unwrap();
            let response: LivePoolAdminResponse = serde_json::from_str(&response).unwrap();
            assert_eq!(response.exit_code, 1);
            let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
                panic!("invalid source should refuse before mutation");
            };
            assert!(message.contains(expected), "{target}: {message}");
        }
        let snapshots = runtime.lock().unwrap().list_volume_snapshots().unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].path, "vol@seed");

        owner.stop();
        assert!(!runtime_dir.join("owner.json").exists());
        assert!(!runtime_dir.join("owner.sock").exists());
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn volume_clone_and_snapshot_mutation_targets_are_exact() {
        for command in [
            LivePoolAdminCommand::SnapshotCreate,
            LivePoolAdminCommand::SnapshotDestroy,
            LivePoolAdminCommand::SnapshotRollback,
        ] {
            let mut request = LivePoolAdminRequest::new(command, "tank");
            request.args = LivePoolAdminArgs(
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String("vol@before".to_string()),
                )]
                .into_iter()
                .collect(),
            );
            assert_eq!(volume_mutation_targets(&request).unwrap(), vec!["vol"]);

            request.args = LivePoolAdminArgs(
                [(
                    "target".to_string(),
                    LivePoolAdminArg::String("vol@snap@nested".to_string()),
                )]
                .into_iter()
                .collect(),
            );
            assert_eq!(volume_mutation_targets(&request).unwrap(), vec!["vol@snap"]);

            request.args = LivePoolAdminArgs(
                [(
                    "name".to_string(),
                    LivePoolAdminArg::String("before".to_string()),
                )]
                .into_iter()
                .collect(),
            );
            assert!(volume_mutation_targets(&request).is_err());
        }

        let mut create =
            LivePoolAdminRequest::new(LivePoolAdminCommand::SnapshotCloneCreate, "tank");
        create.args = LivePoolAdminArgs(
            [
                (
                    "clone".to_string(),
                    LivePoolAdminArg::String("clone".to_string()),
                ),
                (
                    "source".to_string(),
                    LivePoolAdminArg::String("vol@before".to_string()),
                ),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            volume_mutation_targets(&create).unwrap(),
            vec!["vol", "clone"]
        );
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn named_volume_detach_refuses_busy_then_waits_for_exact_close() {
        use std::sync::mpsc::channel;

        let exports = Arc::new(BlockExportState::new(None));
        let owner = Arc::new(AtomicBool::new(false));
        let first = Arc::new(AtomicBool::new(false));
        let sibling = Arc::new(AtomicBool::new(false));
        let (stop, inbox) = channel();
        reserve_block_export(&exports, &owner, "tank", "vol", &first, stop, None).unwrap();
        reserve_block_export(&exports, &owner, "tank", "other", &sibling, channel().0, None).unwrap();
        note_block_export_serving(&exports, "vol", &first, 7);
        note_block_export_serving(&exports, "other", &sibling, 8);
        let spawn_detach = || {
            let exports = Arc::clone(&exports);
            let (done, result) = channel();
            let join = thread::spawn(move || done.send(stop_named_attachment(&exports, "vol")).unwrap());
            (join, result)
        };
        let (join, result) = spawn_detach();
        inbox.recv_timeout(Duration::from_secs(3)).unwrap()
            .send(Err(std::io::Error::from_raw_os_error(libc::EBUSY))).unwrap();
        assert!(result.recv_timeout(Duration::from_secs(3)).unwrap().is_err());
        join.join().unwrap();
        assert_eq!(exports.state.lock().unwrap().active["vol"].device, Some(7));
        assert!(!first.load(Ordering::Acquire));

        let (join, result) = spawn_detach();
        inbox.recv_timeout(Duration::from_secs(3)).unwrap().send(Ok(())).unwrap();
        assert!(stop_named_attachment(&exports, "vol").unwrap_err().contains("in progress"));
        assert!(result.try_recv().is_err());
        let stale = Arc::new(AtomicBool::new(false));
        clear_block_export(&exports, "vol", &stale, Some(Ok(())));
        assert!(result.try_recv().is_err());
        clear_block_export(&exports, "vol", &first, Some(Err("flush failed".into())));
        assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap(), Err("flush failed".into()));
        join.join().unwrap();
        assert_eq!(exports.state.lock().unwrap().active["other"].device, Some(8));
        assert!(!owner.load(Ordering::Acquire));
        assert!(!sibling.load(Ordering::Acquire));
    }

    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    #[test]
    fn mixed_export_refusal_keeps_attachment_and_admission_live() {
        let exports = Arc::new(BlockExportState::new(None));
        let owner_shutdown = Arc::new(AtomicBool::new(false));
        let first = Arc::new(AtomicBool::new(false));
        let next = Arc::new(AtomicBool::new(false));
        reserve_block_export(&exports, &owner_shutdown, "tank", "vol", &first, std::sync::mpsc::channel().0, None).unwrap();

        let refused =
            shutdown_with_block_admission_closed::<()>(&exports, || panic!("would unmount"));

        assert!(refused.unwrap_err().contains("block attachment 'vol' is busy"));
        assert!(!first.load(Ordering::Acquire));

        clear_block_export(&exports, "vol", &first, Some(Ok(())));
        assert_eq!(
            shutdown_with_block_admission_closed::<()>(&exports, || Err("FUSE busy".into())),
            Err("FUSE busy".into()),
        );
        reserve_block_export(&exports, &owner_shutdown, "tank", "vol", &next, std::sync::mpsc::channel().0, None).unwrap();
        clear_block_export(&exports, "vol", &next, Some(Ok(())));
        assert_eq!(
            shutdown_with_block_admission_closed(&exports, || Ok("checked mountpoint")),
            Ok("checked mountpoint"),
        );
        assert!(reserve_block_export(&exports, &owner_shutdown, "tank", "vol", &first, std::sync::mpsc::channel().0, None).is_err());
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn standalone_export_excludes_siblings_without_changing_original() {
        let original = Arc::new(AtomicBool::new(false));
        let sibling = Arc::new(AtomicBool::new(false));
        let exports = Arc::new(BlockExportState::new(Some(ActiveBlockExport {
            volume: "original".into(),
            shutdown: original.clone(),
        })));
        assert_eq!(
            reserve_block_export(&exports, &original, "tank", "sibling", &sibling, std::sync::mpsc::channel().0, None),
            Err("original standalone ublk disk is still starting".into()),
        );
        note_block_export_serving(&exports, "original", &original, 0);
        reserve_block_export(&exports, &original, "tank", "sibling", &sibling, std::sync::mpsc::channel().0, None).unwrap();

        let error =
            shutdown_with_block_admission_closed::<()>(&exports, || panic!("would stop original"))
                .unwrap_err();
        assert!(error.contains("block attachment 'sibling' is busy"));
        assert!(!original.load(Ordering::Acquire));
        assert!(!sibling.load(Ordering::Acquire));
        clear_block_export(&exports, "sibling", &sibling, Some(Ok(())));
        assert_eq!(
            shutdown_with_block_admission_closed::<()>(&exports, || Err("original busy".into())),
            Err("original busy".into()),
        );
        reserve_block_export(&exports, &original, "tank", "sibling", &sibling, std::sync::mpsc::channel().0, None).unwrap();
        stop_active_block_exports(&exports);
        clear_block_export(&exports, "original", &original, None);
        assert!(exports.state.lock().unwrap().active.contains_key("sibling"));
        assert!(sibling.load(Ordering::Acquire));
        clear_block_export(&exports, "sibling", &sibling, Some(Err("sibling drain failed".into())));
        assert_eq!(wait_for_block_export_stop(&exports), Err("sibling drain failed".into()));
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn block_export_reservation_refuses_owner_shutdown() {
        let owner_shutdown = Arc::new(AtomicBool::new(true));
        let export_shutdown = Arc::new(AtomicBool::new(false));
        let active = Arc::new(BlockExportState::new(None));

        let error = reserve_block_export(&active, &owner_shutdown, "tank", "vol", &export_shutdown, std::sync::mpsc::channel().0, None)
            .unwrap_err();

        assert_eq!(error, "live owner is shutting down");
        assert!(active.state.lock().unwrap().active.is_empty());
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn distinct_volumes_keep_their_own_incarnations_until_pool_drain() {
        let exports = Arc::new(BlockExportState::new(None));
        let owner = Arc::new(AtomicBool::new(false));
        let token = || Arc::new(AtomicBool::new(false));
        let (first, sibling, replacement) = (token(), token(), token());
        let reserve = |name, flag| reserve_block_export(&exports, &owner, "tank", name, flag, std::sync::mpsc::channel().0, None);
        reserve("a", &first).unwrap();
        reserve("b", &sibling).unwrap();
        assert!(reserve("a", &replacement).is_err());
        clear_block_export(&exports, "a", &first, Some(Ok(())));
        reserve("a", &replacement).unwrap();
        clear_block_export(&exports, "a", &first, Some(Err("stale".into())));
        assert!(reserve("a", &first).is_err());
        stop_active_block_exports(&exports);
        assert!(!first.load(Ordering::Acquire));
        assert!(sibling.load(Ordering::Acquire) && replacement.load(Ordering::Acquire));
        assert!(reserve("c", &first).is_err());
        clear_block_export(&exports, "b", &sibling, Some(Err("first failure".into())));
        assert!(exports.state.lock().unwrap().active.contains_key("a"));
        clear_block_export(
            &exports,
            "a",
            &replacement,
            Some(Err("later failure".into())),
        );
        assert_eq!(
            wait_for_block_export_stop(&exports),
            Err("first failure".into())
        );
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn block_export_drain_propagates_carrier_failure() {
        let export_shutdown = Arc::new(AtomicBool::new(false));
        let active = Arc::new(BlockExportState::new(Some(ActiveBlockExport {
            volume: "vol".to_string(),
            shutdown: Arc::clone(&export_shutdown),
        })));

        clear_block_export(
            &active,
            "vol",
            &export_shutdown,
            Some(Err("ublk drain refused".to_string())),
        );

        #[cfg(target_os = "linux")]
        {
            let exports = active.state.lock().unwrap();
            // Before final teardown consumes the failure, the still-running
            // owner must not treat a now-empty registry as a clean detach.
            assert!(exports.active.is_empty());
            assert!(!exports.closing);
            assert!(!exports.is_quiescent_for_topology());
        }
        assert_eq!(
            wait_for_block_export_stop(&active),
            Err("ublk drain refused".to_string())
        );
    }

    #[cfg(feature = "block-volume")]
    #[test]
    fn client_disconnect_requests_block_stop() {
        let (server, client) = UnixStream::pair().expect("create client socket pair");
        let stop = Arc::new(AtomicBool::new(false));
        let client_disconnected = Arc::new(AtomicBool::new(false));
        let monitor = monitor_client_disconnect(server, stop, Arc::clone(&client_disconnected), None);

        drop(client);
        monitor.join().expect("join disconnect monitor");

        assert!(client_disconnected.load(Ordering::Acquire));
    }

    #[test]
    fn request_uuid_validation_accepts_name_only_requests() {
        let manifest = manifest();

        assert!(validate_requested_pool_uuid(None, &manifest).is_ok());
    }

    #[test]
    fn request_uuid_validation_rejects_mismatched_uuid() {
        let manifest = manifest();

        let err = validate_requested_pool_uuid(Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), &manifest)
            .unwrap_err();

        assert!(err.contains("owns uuid 0123456789abcdeffedcba9876543210"));
        assert!(err.contains("not requested uuid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }

    #[test]
    fn read_only_pool_repair_gate_is_exact_and_reports_live_owner_truth() {
        let mut manifest = manifest();
        manifest.read_only = true;
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolRepair, "tank");
        request.output = LivePoolAdminOutput::MachineJson;

        let response = read_only_pool_repair_gate(&request, &manifest)
            .expect("read-only repair must be refused before Pool-owner dispatch");

        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::MachineJson(machine_json) = response.body else {
            panic!("read-only repair refusal should remain a command report");
        };
        let report: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(report["pool"], "tank");
        assert_eq!(report["pool_name"], "tank");
        assert_eq!(report["pool_uuid"], manifest.pool_uuid);
        assert_eq!(report["state_source"], "live-owner");
        assert_eq!(report["outcome"], "refused");
        assert_eq!(report["repair_attempted"], false);
        assert_eq!(report["repair_completed"], false);
        assert_eq!(report["repair_writeback"], false);
        assert_eq!(report["receipt_publication"], "not-attempted");
        assert_eq!(
            report["previous_receipt_generation"],
            serde_json::Value::Null
        );
        assert_eq!(report["clean_source"], serde_json::Value::Null);
        assert_eq!(report["corrupt_target"], serde_json::Value::Null);
        assert_eq!(report["authenticated_root_published"], false);
        assert_eq!(report["authenticated_root_state"], "not-started");
        assert_eq!(report["re_scrub"], serde_json::Value::Null);
        assert_eq!(report["refusal"]["code"], "read-only-owner");

        request.output = LivePoolAdminOutput::Human;
        let response = read_only_pool_repair_gate(&request, &manifest)
            .expect("read-only repair must carry a human refusal report");
        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Text(text) = response.body else {
            panic!("human read-only repair refusal should remain a command report");
        };
        assert!(text.contains("pool repair: tank"));
        assert!(text.contains("source:                 live owner (mounted PoolDatasetOwner)"));
        assert!(text.contains("outcome:                refused"));
        assert!(text.contains("repair attempt:         no"));
        assert!(text.contains("writeback:              none"));
        assert!(text.contains("receipt publication:    not-attempted"));
        assert!(text.contains("authenticated root:     not-started"));
        assert!(text.contains("re-scrub:               not run"));
        assert!(text.contains("refusal:                read-only-owner:"));

        manifest.read_only = false;
        assert!(read_only_pool_repair_gate(&request, &manifest).is_none());
        manifest.read_only = true;
        request.command = LivePoolAdminCommand::PoolScrub;
        assert!(read_only_pool_repair_gate(&request, &manifest).is_none());
    }

    fn assert_typed_malformed(response: LivePoolAdminResponse) -> String {
        assert_eq!(response.exit_code, 2);
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("malformed request should carry typed machine JSON");
        };

        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("malformed")
        );
        message
    }

    #[test]
    fn pool_name_mismatch_uses_typed_malformed_error() {
        let manifest = manifest();
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolStatus, "other");
        request.pool_uuid = Some("0123456789abcdeffedcba9876543210".to_string());

        let response = validate_request_pool_identity(&request, &manifest).unwrap_err();
        let message = assert_typed_malformed(response);

        assert!(message.contains("cannot serve pool 'other'"));
    }

    #[test]
    fn pool_uuid_mismatch_uses_typed_malformed_error() {
        let manifest = manifest();
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolStatus, "tank");
        request.pool_uuid = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string());

        let response = validate_request_pool_identity(&request, &manifest).unwrap_err();
        let message = assert_typed_malformed(response);

        assert!(message.contains("owns uuid 0123456789abcdeffedcba9876543210"));
        assert!(message.contains("not requested uuid aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }

    #[test]
    fn typed_request_payload_preserves_pool_uuid() {
        let request = LivePoolAdminRequest {
            version: LIVE_POOL_ADMIN_PROTOCOL_VERSION,
            command: LivePoolAdminCommand::DatasetList,
            pool: "tank".to_string(),
            pool_uuid: Some("0123456789abcdeffedcba9876543210".to_string()),
            output: LivePoolAdminOutput::MachineJson,
            byte_units: ByteUnits::default(),
            args: LivePoolAdminArgs::default(),
        };

        let payload: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();

        assert_eq!(
            payload.get("pool_uuid").and_then(serde_json::Value::as_str),
            Some("0123456789abcdeffedcba9876543210")
        );
    }

    #[test]
    fn delegated_unsupported_admin_request_uses_typed_command_error() {
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetList, "tank");
        request.args = LivePoolAdminArgs(
            [(
                "type".to_string(),
                LivePoolAdminArg::String("filesystem".to_string()),
            )]
            .into_iter()
            .collect(),
        );

        let response = unsupported_admin_command_response(&request);

        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("unsupported admin request should carry typed machine JSON");
        };
        assert_eq!(
            message,
            "unsupported live-owner command tidefsctl filesystem list"
        );
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("unsupported_command")
        );
        assert_eq!(
            value.get("command").and_then(serde_json::Value::as_str),
            Some("filesystem")
        );
        assert_eq!(
            value.get("operation").and_then(serde_json::Value::as_str),
            Some("list")
        );
    }

    #[test]
    fn delegated_unsupported_pool_rotation_uses_public_pool_command() {
        let request = LivePoolAdminRequest::new(LivePoolAdminCommand::DatasetRotateKey, "tank");
        let response = unsupported_admin_command_response(&request);

        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("unsupported Pool rotation should carry typed machine JSON");
        };
        assert_eq!(
            message,
            "unsupported live-owner command tidefsctl pool rotate-key"
        );
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(value["command"], "pool");
        assert_eq!(value["operation"], "rotate-key");
    }

    #[test]
    fn unknown_wire_command_decodes_as_typed_unsupported_command() {
        let err = decode_live_pool_admin_request(
            r#"{"version":1,"command":"cluster_promote","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
        )
        .unwrap_err();

        assert_eq!(err.exit_code, 1);
        let response = live_admin_typed_error(err);
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("unsupported command should carry typed machine JSON");
        };
        assert_eq!(
            message,
            "unsupported live-owner command tidefsctl cluster promote"
        );
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("unsupported_command")
        );
        assert_eq!(
            value.get("command").and_then(serde_json::Value::as_str),
            Some("cluster")
        );
        assert_eq!(
            value.get("operation").and_then(serde_json::Value::as_str),
            Some("promote")
        );
    }

    #[test]
    fn snapshot_bookmark_wire_commands_decode_to_typed_routes() {
        for (command, operation) in [
            (LivePoolAdminCommand::SnapshotBookmarkCreate, "bookmark create"),
            (LivePoolAdminCommand::SnapshotBookmarkDelete, "bookmark delete"),
        ] {
            assert_eq!(LivePoolAdminCommand::from_parts("snapshot", operation).unwrap(), command);
            let request = LivePoolAdminRequest::new(command, "tank");
            let wire = serde_json::to_string(&request).unwrap();
            assert_eq!(decode_live_pool_admin_request(&wire).unwrap().command, command);
        }
    }

    #[test]
    fn device_status_wire_command_decodes_to_typed_route() {
        let request = decode_live_pool_admin_request(
            r#"{"version":1,"command":"device_status","pool":"tank","pool_uuid":null,"output":"machine_json","args":{}}"#,
        )
        .unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::DeviceStatus);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        assert_eq!(request.pool, "tank");
    }

    #[test]
    fn device_offline_and_online_wire_commands_decode_to_typed_routes() {
        for (wire, expected) in [
            ("device_offline", LivePoolAdminCommand::DeviceOffline),
            ("device_online", LivePoolAdminCommand::DeviceOnline),
        ] {
            let request = decode_live_pool_admin_request(&format!(
                r#"{{"version":1,"command":"{wire}","pool":"tank","pool_uuid":null,"output":"machine_json","args":{{"device_guid":{{"type":"string","value":"11111111111111111111111111111111"}}}}}}"#
            ))
            .unwrap();
            assert_eq!(request.command, expected);
            assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
            assert_eq!(request.pool, "tank");
        }
    }

    #[test]
    fn device_status_without_engine_source_returns_typed_refusal() {
        let request = LivePoolAdminRequest::new(LivePoolAdminCommand::DeviceStatus, "tank");

        let response = unsupported_admin_command_response(&request);

        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("device status refusal should carry typed machine detail");
        };
        assert_eq!(
            message,
            "unsupported live-owner command tidefsctl device status"
        );
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(value["kind"], "unsupported_command");
        assert_eq!(value["command"], "device");
        assert_eq!(value["operation"], "status");
    }

    #[test]
    fn unknown_request_envelope_field_decodes_as_typed_malformed() {
        let err = decode_live_pool_admin_request(
            r#"{"version":1,"command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{},"unexpected":true}"#,
        )
        .unwrap_err();

        assert_eq!(err.exit_code, 2);
        assert_eq!(err.kind, LivePoolAdminErrorKind::Malformed);
        assert!(err.message.contains("unknown field `unexpected`"));
    }

    #[test]
    fn malformed_wire_version_decodes_as_typed_malformed() {
        for (payload, detail) in [
            (
                r#"{"command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
                "missing version",
            ),
            (
                r#"{"version":"1","command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
                "malformed version",
            ),
            (
                r#"{"version":-1,"command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
                "malformed version",
            ),
            (
                r#"{"version":1.0,"command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
                "malformed version",
            ),
            (
                r#"{"version":65536,"command":"pool_status","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
                "malformed version",
            ),
        ] {
            let err = decode_live_pool_admin_request(payload).unwrap_err();

            assert_eq!(err.exit_code, 2);
            assert_eq!(err.kind, LivePoolAdminErrorKind::Malformed);
            let response = live_admin_typed_error(err);
            let LivePoolAdminResponseBody::Error {
                message,
                machine_json: Some(machine_json),
            } = response.body
            else {
                panic!("malformed version should carry typed machine JSON");
            };
            assert!(message.contains(detail));
            let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
            assert_eq!(
                value.get("kind").and_then(serde_json::Value::as_str),
                Some("malformed")
            );
        }
    }

    #[test]
    fn unsupported_version_takes_precedence_over_unknown_wire_command() {
        let err = decode_live_pool_admin_request(
            r#"{"version":42,"command":"cluster_promote","pool":"tank","pool_uuid":null,"output":"human","args":{}}"#,
        )
        .unwrap_err();

        assert_eq!(err.exit_code, 2);
        assert_eq!(
            err.kind,
            LivePoolAdminErrorKind::UnsupportedVersion { version: 42 }
        );
        let response = live_admin_typed_error(err);
        let LivePoolAdminResponseBody::Error {
            message: _,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("unsupported version should carry typed machine JSON");
        };
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("unsupported_version")
        );
        assert_eq!(
            value.get("version").and_then(serde_json::Value::as_u64),
            Some(42)
        );
    }

    #[test]
    fn filesystem_mount_is_the_only_mount_route_and_requires_a_typed_target() {
        assert!(LivePoolAdminCommand::from_parts("pool", "mount").is_err());
        assert!(serde_json::from_str::<LivePoolAdminCommand>("\"pool_mount\"").is_err());
        let manifest = manifest();
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::FilesystemMount, "tank");
        assert!(filesystem_mount_request_args(&request.args).is_err());
        for (name, value) in [("dataset", "root"), ("mountpoint", "/mnt/other"), ("read_only", "yes")] {
            request.args.0.insert(name.into(), LivePoolAdminArg::String(value.into()));
        }
        assert!(filesystem_mount_request_args(&request.args).is_err());
        request.args.0.insert("read_only".into(), LivePoolAdminArg::Bool(true));
        let (point, dataset, read_only) = filesystem_mount_request_args(&request.args).unwrap();
        assert!(read_only);
        assert_eq!((point, dataset), ("/mnt/other", "root"));
        let response = filesystem_mount_refused(&manifest, point, dataset);
        assert_eq!(response.exit_code, 1);
        request.args.0.insert("active_worker_limit".into(), LivePoolAdminArg::U64(0));
        assert!(filesystem_mount_request_args(&request.args).is_err());
    }

    #[test]
    fn pool_import_malformed_args_fail_closed() {
        let manifest = manifest();
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolImport, "tank");
        request.args.0.insert(
            "devices".to_string(),
            LivePoolAdminArg::Array(vec![LivePoolAdminArg::String("/dev/member".into())]),
        );

        let message = assert_typed_malformed(already_owned(&request, &manifest, true));

        assert!(message.contains("unsupported argument 'devices'"));

        request.args.0.clear();
        request.args.0.insert("no_mount".into(), LivePoolAdminArg::U64(1));
        let message = assert_typed_malformed(already_owned(&request, &manifest, true));
        assert!(message.contains("argument 'no_mount' must be a boolean"));

        request.args.0.insert("no_mount".into(), LivePoolAdminArg::Bool(true));
        request.args.0.insert("mountpoint".into(), LivePoolAdminArg::String("/mnt/tank".into()));
        let message = assert_typed_malformed(already_owned(&request, &manifest, true));
        assert!(message.contains("'no_mount' and 'mountpoint' cannot be used together"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires /dev/fuse in a private Linux mount namespace"]
    fn pool_export_receipt_requires_winning_fuse_shutdown_admission() {
        use crate::fuse_vfs_adapter::FuseVfsAdapter;
        use tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem;
        use tidefs_local_filesystem::{PoolDatasetOwner, RootAuthenticationKey};

        let scratch = tempfile::tempdir().unwrap();
        let backing = scratch.path().join("store");
        let path = scratch.path().join("mount");
        fs::create_dir(&backing).unwrap();
        fs::create_dir(&path).unwrap();
        let pool = SharedPoolDatasetOwner::new(
            PoolDatasetOwner::open_with_root_authentication_key(
                &backing,
                tidefs_local_object_store::StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            )
            .unwrap(),
        );
        let adapter = FuseVfsAdapter::new(Box::new(VfsLocalFileSystem::from_shared_filesystem(
            pool.clone(),
        )))
        .unwrap();
        let engine = adapter.engine_handle();
        let replacement = adapter.dataset_replacement_handle();
        let session = fuser::spawn_mount2(adapter, &path, &[]).unwrap();
        crate::wait_for_mount_init(&session).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut owner = start_local_fuse_owner(
            LiveOwnerConfig {
                pool_name: "tank".into(),
                pool_uuid: [0x54; 16],
                backing_dir: backing,
                mountpoint: path.clone(),
                runtime_dir: scratch.path().join("run"),
                read_only: false,
                rebuild_only: false,
            },
            engine,
            replacement,
            pool.clone(),
            Arc::clone(&shutdown),
            RootCarrierStartup::Managed {
                session: Some(session),
                path: &path,
                exit_on_unmount: false,
                policy: ManagedRootPolicy {
                    profile: CoherencyProfile::Strict,
                    fixed_read_cache: false,
                    request_demand: None,
                    writeback_cache_timeout: None,
                    fs_name: "tidefs".into(),
                    mount_options: Default::default(),
                },
            },
        )
        .unwrap_or_else(|error| panic!("start mounted test owner: {}", error.reason));
        let endpoint = owner.endpoint.as_ref().unwrap();
        let manifest: LiveOwnerManifest =
            serde_json::from_slice(&fs::read(&endpoint.manifest_path).unwrap()).unwrap();
        let mut client = UnixStream::connect(&endpoint.socket_path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolExport, "tank");
        request.output = LivePoolAdminOutput::MachineJson;
        assert!(!shutdown.load(Ordering::Acquire));
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shutdown.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            shutdown.load(Ordering::Acquire),
            "first export did not admit shutdown"
        );
        assert!(!FuseExportUnmount::path_is_mountpoint(&path).unwrap());
        owner.drain_carriers().unwrap();
        crate::close_mounted_filesystem(&pool).unwrap();
        owner.retire_endpoint().unwrap();
        owner.complete_export(Ok(()));

        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        let first: LivePoolAdminResponse = serde_json::from_str(&reply).unwrap();
        assert_eq!(first.exit_code, 0, "{first:?}");
        let LivePoolAdminResponseBody::MachineJson(report) = first.body else {
            panic!("first export did not return a completion receipt");
        };
        let report: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(
            report["mountpoint"],
            path.canonicalize().unwrap().to_str().unwrap()
        );
        assert_eq!(report["shutdown_completed"], true);

        // Enter at the export handler to select the race deterministically:
        // the second client passed the early dispatch check but reached the
        // registry only once the real socket request had admitted shutdown.
        let late = pool_export(
            &request,
            &manifest,
            #[cfg(feature = "block-volume")]
            &owner.block_export,
            &owner.export_completion,
            &shutdown,
        );
        eprintln!(
            "checked primary: {}; delayed reply: {late:?}",
            report["mountpoint"]
        );
        assert_eq!(late.exit_code, 1, "{late:?}");
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json,
        } = late.body
        else {
            panic!("late export did not return a refusal");
        };
        assert!(message.contains("pool owner is shutting down"));
        assert!(machine_json.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pool_export_mount_identity_requires_one_fuse_mount() {
        let path = Path::new("/mnt/with space");
        let fuse = b"42 20 0:18 / /mnt/with\\040space rw - fuse tidefs rw\n";
        assert_eq!(
            FuseExportUnmount::mount_from_table(path, fuse).unwrap(),
            FuseMountIdentity { id: 42, device: (0, 18) }
        );
        let foreign = b"43 20 0:19 / /mnt/with\\040space rw - tmpfs tmpfs rw\n";
        assert!(FuseExportUnmount::mount_from_table(path, foreign).is_err());
        assert!(
            FuseExportUnmount::mount_from_table(path, &[fuse.as_slice(), foreign].concat())
                .is_err()
        );
        assert!(FuseExportUnmount::mount_from_table(path, b"").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn self_parented_mount_root_is_not_a_cover() {
        let path = PathBuf::from("/parent/mnt");
        let table = b"1 1 0:2 / / rw - rootfs rootfs rw\n\
                      28 1 0:25 / /parent/mnt rw - fuse tidefs rw\n";
        let identity = FuseExportUnmount::mount_from_table(&path, table).unwrap();
        let mount = FuseExportUnmount { path, identity };
        let open: Vec<_> = mountinfo_rows(table).collect();
        assert_eq!(mount.check_visible_mount(&open), Ok(true));
        assert!(mount.is_visible_in_inventory(&open));

        let covered = [table.as_slice(), b"29 1 0:29 / /parent rw - tmpfs tmpfs rw\n"].concat();
        let hidden: Vec<_> = mountinfo_rows(&covered).collect();
        assert!(mount.check_visible_mount(&hidden).unwrap_err().contains("hidden by an ancestor mount"));
        assert!(!mount.is_visible_in_inventory(&hidden));
    }

    #[test]
    fn pool_export_malformed_args_fail_before_shutdown() {
        let manifest = manifest();
        let shutdown = Arc::new(AtomicBool::new(false));
        let export_completion = PoolExportCompletion::new();
        export_completion.complete(Ok(()));
        #[cfg(feature = "block-volume")]
        let block_export = Arc::new(BlockExportState::new(None));
        let mut valid = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolExport, "tank");
        valid
            .args
            .0
            .insert("force".to_string(), LivePoolAdminArg::Bool(true));

        let response = pool_export(
            &valid,
            &manifest,
            #[cfg(feature = "block-volume")]
            &block_export,
            &export_completion,
            &shutdown,
        );

        assert_eq!(response.exit_code, 0);
        assert!(shutdown.load(Ordering::Acquire));
        let LivePoolAdminResponseBody::Text(text) = response.body else {
            panic!("completed export should return text");
        };
        assert!(text.contains("pool exported: tank"));
        assert!(text.contains("Pool export completed"));

        for (name, value, detail) in [
            (
                "force",
                LivePoolAdminArg::String("yes".to_string()),
                "argument 'force' must be a boolean",
            ),
            (
                "unexpected",
                LivePoolAdminArg::Bool(true),
                "unsupported argument 'unexpected'",
            ),
        ] {
            let shutdown = Arc::new(AtomicBool::new(false));
            let export_completion = PoolExportCompletion::new();
            #[cfg(feature = "block-volume")]
            let block_export = Arc::new(BlockExportState::new(None));
            let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolExport, "tank");
            request.args.0.insert(name.to_string(), value);

            let message = assert_typed_malformed(pool_export(
                &request,
                &manifest,
                #[cfg(feature = "block-volume")]
                &block_export,
                &export_completion,
                &shutdown,
            ));

            assert!(message.contains(detail));
            assert!(!shutdown.load(Ordering::Acquire));
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let export_completion = PoolExportCompletion::new();
        let thread_completion = export_completion.clone();
        let failure_manifest = manifest.clone();
        let request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolExport, "tank");
        let export = thread::spawn(move || {
            #[cfg(feature = "block-volume")]
            let block_export = Arc::new(BlockExportState::new(None));
            pool_export(
                &request,
                &failure_manifest,
                #[cfg(feature = "block-volume")]
                &block_export,
                &thread_completion,
                &thread_shutdown,
            )
        });
        while !shutdown.load(Ordering::Acquire) {
            thread::yield_now();
        }
        assert!(
            !export.is_finished(),
            "request acceptance must not complete pool export"
        );
        export_completion.complete(Err("label export refused".to_string()));
        let response = export.join().unwrap();
        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
            panic!("failed export should return an error");
        };
        assert!(message.contains("label export refused"));
    }

    #[test]
    fn export_completion_reports_endpoint_removal_failure() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        fs::create_dir(&socket_path).unwrap();
        let manifest_path = dir.path().join("owner.json");

        let error = cleanup_endpoint_result(&socket_path, &manifest_path).unwrap_err();

        assert!(error.contains("remove live owner socket"));
        assert!(error.contains(socket_path.to_string_lossy().as_ref()));
    }

    #[test]
    fn export_completion_preserves_operation_and_endpoint_errors() {
        assert_eq!(
            combine_completion_results(
                Err("label export refused".to_string()),
                Err("remove owner endpoint refused".to_string()),
            ),
            Err("label export refused; additionally remove owner endpoint refused".to_string())
        );
    }

    fn destroy_request(wants_json: bool) -> LivePoolAdminRequest {
        LivePoolAdminRequest {
            version: LIVE_POOL_ADMIN_PROTOCOL_VERSION,
            command: LivePoolAdminCommand::PoolDestroy,
            pool: "tank".to_string(),
            pool_uuid: Some("0123456789abcdeffedcba9876543210".to_string()),
            output: if wants_json {
                LivePoolAdminOutput::MachineJson
            } else {
                LivePoolAdminOutput::Human
            },
            byte_units: ByteUnits::default(),
            args: LivePoolAdminArgs(
                [
                    ("force".to_string(), LivePoolAdminArg::Bool(true)),
                    ("zero_superblock".to_string(), LivePoolAdminArg::Bool(true)),
                ]
                .into_iter()
                .collect(),
            ),
        }
    }

    #[test]
    fn pool_destroy_json_refusal_names_safe_offline_boundary() {
        let manifest = manifest();
        let request = destroy_request(true);

        let response = pool_destroy_refused(&request, &manifest, Some(true));

        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error {
            message: _,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("destroy refusal should carry machine JSON");
        };
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(value["state"], "DestroyRefusedLiveOwnerMounted");
        assert_eq!(value["mounted_dataset_refusal"], true);
        assert_eq!(value["mountpoint"], manifest.mountpoint);
        assert_eq!(
            value.get("code").and_then(serde_json::Value::as_str),
            Some("live-owner-pool-destroy-refused")
        );
        assert_eq!(
            value
                .get("force_requested")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            value
                .get("zero_superblock_requested")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            value
                .get("shutdown_requested")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            value
                .get("label_superblock_action")
                .and_then(serde_json::Value::as_str),
            Some("none")
        );
        assert_eq!(
            value
                .get("product_claim_evidence")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        let safe_path = value
            .get("safe_path")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert!(safe_path.contains("pool export tank"));
        assert!(safe_path.contains("--devices <exported-device>"));
        assert!(safe_path.contains("--zero-superblock"));
        let error = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert!(error.contains("fail-closed"));
        assert!(!error.contains("not implemented"));
    }

    #[test]
    fn pool_destroy_refusal_does_not_guess_when_the_mount_registry_is_unavailable() {
        let response = pool_destroy_refused(&destroy_request(true), &manifest(), None);
        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error { message, machine_json: Some(body) } = response.body else {
            panic!("expected a structured destroy refusal");
        };
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["state"], "DestroyRefusedLiveOwner");
        assert_eq!(value["mounted_dataset_refusal"], serde_json::Value::Null);
        assert_eq!(value["mountpoint"], serde_json::Value::Null);
        assert_eq!(value["shutdown_requested"], false);
        assert_eq!(value["label_superblock_action"], "none");
        assert!(message.contains("filesystem mount state is unknown"));
    }

    #[test]
    fn pool_destroy_unknown_arg_fails_closed() {
        let manifest = manifest();
        let mut request = destroy_request(false);
        request
            .args
            .0
            .insert("unexpected".to_string(), LivePoolAdminArg::Bool(true));

        let message = assert_typed_malformed(pool_destroy_refused(&request, &manifest, None));

        assert!(message.contains("unsupported argument 'unexpected'"));
    }

    #[test]
    fn typed_error_response_preserves_error_kind_machine_json() {
        let response = live_admin_typed_error(LivePoolAdminError::unsupported_version(42));

        assert_eq!(response.exit_code, 2);
        let LivePoolAdminResponseBody::Error {
            message: _,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("typed error should carry machine JSON");
        };

        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("unsupported_version")
        );
        assert_eq!(
            value.get("version").and_then(serde_json::Value::as_u64),
            Some(42)
        );
    }

    #[test]
    fn empty_live_owner_request_uses_typed_malformed_error() {
        let response = live_admin_malformed("empty live-owner request");

        assert_eq!(response.exit_code, 2);
        let LivePoolAdminResponseBody::Error {
            message,
            machine_json: Some(machine_json),
        } = response.body
        else {
            panic!("empty request should carry typed malformed machine JSON");
        };

        assert_eq!(message, "empty live-owner request");
        let value: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
        assert_eq!(
            value.get("kind").and_then(serde_json::Value::as_str),
            Some("malformed")
        );
    }

    #[test]
    fn pool_destroy_text_refusal_records_state_machine() {
        let manifest = manifest();
        let request = destroy_request(false);

        let response = pool_destroy_refused(&request, &manifest, Some(true));

        assert_eq!(response.exit_code, 1);
        let LivePoolAdminResponseBody::Error {
            message: error,
            machine_json,
        } = response.body
        else {
            panic!("destroy refusal should explain why");
        };
        assert!(machine_json.is_none());
        assert!(error.contains("allowed_state: exported/offline pool"));
        assert!(error.contains("shutdown_sequence"));
        assert!(error.contains("label_superblock_action: none"));
        assert!(error.contains("crash_retry"));
        assert!(error.contains("pool destroy tank --devices"));
        assert!(error.contains("local-pool-device-lifecycle remains blocked"));
        assert!(!error.contains("not implemented"));
    }
}
