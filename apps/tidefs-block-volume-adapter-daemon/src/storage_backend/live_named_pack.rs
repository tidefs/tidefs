// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One bounded administrative turn on the original serving volume.
use super::{PoolVolumeBackend, PoolVolumeOwner};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};
use tidefs_local_object_store::{pool::NamedPackDirectoryCandidate, ObjectKey};
use tidefs_pool_runtime::PoolRuntimeError;

pub enum NamedPackAction {
    Status,
    Configure(PathBuf),
    Move(u64),
    Coalesce(u64),
    Retire(ObjectKey),
}

pub struct NamedPackObservation {
    pub directory: Option<PathBuf>,
    pub moved: Option<bool>,
    pub retired: Option<bool>,
    pub retirement_candidates: Option<Vec<ObjectKey>>,
    pub coalescing_turn: Option<u64>,
    pub coalescing_chunk: Option<u64>,
    pub publication_requires_reopen: bool,
}

pub struct NamedPackControl {
    instance: String,
    tx: SyncSender<Request>,
    next_coalescing_turn: AtomicU64,
}

pub(super) struct NamedPackRequests {
    inbox: Receiver<Request>,
    last_coalescing: Option<CompletedCoalescing>,
}

struct CompletedCoalescing {
    turn: u64,
    chunk: u64,
    candidates: Vec<ObjectKey>,
}

impl CompletedCoalescing {
    fn observe(&self, out: &mut NamedPackObservation) {
        out.coalescing_turn = Some(self.turn);
        out.coalescing_chunk = Some(self.chunk);
        out.retirement_candidates = Some(self.candidates.clone());
    }
}

struct Request {
    volume: String,
    action: NamedPackAction,
    directory: Option<CheckedPackDirectory>,
    coalescing_turn: Option<u64>,
    deadline: Instant,
    reply: mpsc::Sender<Result<NamedPackObservation, String>>,
}

struct CheckedPackDirectory {
    candidate: NamedPackDirectoryCandidate,
    dependencies: HashSet<PathBuf>,
}

impl CheckedPackDirectory {
    fn open(path: &Path) -> Result<Self, String> {
        let candidate = NamedPackDirectoryCandidate::open(path).map_err(|error| error.to_string())?;
        let dependencies = block_dependencies(&candidate)
            .map_err(|error| format!("inspect pack backing dependencies: {error}"))?;
        Ok(Self { candidate, dependencies })
    }
}

impl NamedPackControl {
    pub fn instance(&self) -> &str { &self.instance }

    pub fn request(&self, volume: &str, action: NamedPackAction, instance: Option<&str>)
        -> Result<NamedPackObservation, String>
    {
        if !include!("named_pack_instance.inc") {
            return Err("stale attachment instance; inspect live local-pack status".into());
        }
        let coalescing_turn = if matches!(action, NamedPackAction::Coalesce(_)) {
            Some(self.next_coalescing_turn.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |turn| turn.checked_add(1)).map_err(|_| "coalescing turn numbers exhausted")?)
        } else {
            None
        };
        let (reply, result) = mpsc::channel();
        let deadline = Instant::now() + Duration::from_secs(2);
        // Resolving the directory or querying a loop's backing file can
        // issue I/O on the serving disk. Do both on the admin thread.
        let directory = match &action {
            NamedPackAction::Configure(path) => {
                Some(CheckedPackDirectory::open(path)?)
            }
            _ => None,
        };
        self.tx.try_send(Request {
            volume: volume.into(),
            action,
            directory,
            coalescing_turn,
            deadline,
            reply,
        })
            .map_err(|error| match error {
                TrySendError::Full(_) => "live local-pack request slot busy; retry explicitly",
                TrySendError::Disconnected(_) => "attachment no longer serves local-pack requests",
            })?;
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(_) => Err(match coalescing_turn {
                Some(turn) => format!("local-pack result unknown for coalescing turn {turn}; check this turn in status on attachment {} before retrying", self.instance),
                None => "local-pack result unknown; inspect the same attachment before retrying".into(),
            }),
        }
    }
}

impl PoolVolumeBackend {
    /// Register the original standalone attachment, not a second Pool owner.
    /// Construct a new instance even when Linux reuses a recovered block disk.
    pub fn enable_named_pack_control(&mut self) -> io::Result<Option<NamedPackControl>> {
        let PoolVolumeOwner::Standalone(runtime) = &self.owner else { return Ok(None); };
        if self.clustered_authority.is_some() || self.read_only {
            return Ok(None);
        }
        if self.named_pack_requests.is_some() {
            return Err(io::Error::other("named-pack control is already registered"));
        }
        if !runtime.lock().map_err(|_| io::Error::other("Pool owner poisoned"))?.can_protect_ordinary_root() {
            return Ok(None);
        }
        let mut instance = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut instance)?;
        let (tx, rx) = mpsc::sync_channel(1);
        self.named_pack_requests = Some(NamedPackRequests { inbox: rx, last_coalescing: None });
        let instance = instance.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Some(NamedPackControl { instance, tx, next_coalescing_turn: AtomicU64::new(1) }))
    }

    pub(super) fn service_named_pack_request(&mut self, device: u32) {
        let Some(requests) = self.named_pack_requests.as_mut() else { return; };
        let Ok(Request {
            volume,
            action,
            directory,
            coalescing_turn,
            deadline,
            reply,
        }) = requests.inbox.try_recv()
        else {
            return;
        };
        let result = (|| {
            if Instant::now() >= deadline { return Err("local-pack request expired before starting".into()); }
            let PoolVolumeOwner::Standalone(runtime) = &self.owner else { unreachable!("registered standalone attachment"); };
            let mut runtime = runtime.try_lock().map_err(|_| "live Pool owner busy or unavailable; inspect before retrying")?;
            let writer = self.volume.as_mut().expect("serving standalone volume");
            if runtime.dataset_catalog().lookup(&volume).ok() != Some(writer.dataset_id()) {
                return Err("named packs are controlled on the original attachment only".into());
            }
            let describe = |error: PoolRuntimeError| error.to_string();
            let mut observed = NamedPackObservation {
                directory: None, moved: None, retired: None, retirement_candidates: None,
                coalescing_turn: None, coalescing_chunk: None, publication_requires_reopen: false,
            };
            match action {
                NamedPackAction::Status => {
                    if let Some(done) = include!("named_pack_coalescing_status.inc") {
                        done.observe(&mut observed);
                    }
                }
                NamedPackAction::Configure(_) => {
                    let CheckedPackDirectory { candidate, dependencies } =
                        directory.expect("queued configuration holds its directory");
                    let serving = fs::canonicalize(format!("/sys/block/ublkb{device}"))
                        .map_err(|error| error.to_string())?;
                    if include!("named_pack_block_dependency.inc") {
                        return Err("pack directory depends on the serving ublk attachment".into());
                    }
                    // The sysfs walk cannot follow ublk, NBD or iSCSI servers
                    // to the disks they use, including our own queues.
                    if include!("named_pack_ublk_dependency.inc") {
                        return Err("pack directory depends on an unverified ublk attachment".into());
                    }
                    if include!("named_pack_nbd_dependency.inc") {
                        return Err("pack directory depends on an unverified NBD attachment".into());
                    }
                    if include!("named_pack_iscsi_dependency.inc") {
                        return Err("pack directory depends on an unverified iSCSI attachment".into());
                    }
                    runtime.configure_named_pack_candidate(candidate).map_err(describe)?;
                }
                NamedPackAction::Move(chunk) => {
                    observed.moved = Some(writer.move_named_pack(&mut runtime, chunk).map_err(describe)?);
                }
                NamedPackAction::Coalesce(chunk) => {
                    let turn = coalescing_turn.expect("queued coalescing request has a turn number");
                    let candidates = writer.coalesce_named_packs(&mut runtime, chunk).map_err(describe)?;
                    let done = CompletedCoalescing { turn, chunk, candidates };
                    done.observe(&mut observed);
                    // Store the successful result before trying to reply. A
                    // disconnected or timed-out receiver cannot erase it.
                    requests.last_coalescing = Some(done);
                }
                NamedPackAction::Retire(key) => {
                    observed.retired = Some(runtime.retire_named_pack(key).map_err(describe)?);
                }
            }
            observed.directory = runtime.named_pack_directory().map(PathBuf::from);
            observed.publication_requires_reopen = runtime.publication_requires_reopen();
            Ok(observed)
        })();
        let _ = reply.send(result);
    }
}

// The operator must keep the mount and block graph stable. Anonymous
// filesystems can hide dependencies that the block graph cannot describe.
fn block_dependencies(candidate: &NamedPackDirectoryCandidate) -> io::Result<HashSet<PathBuf>> {
    const GRAPH_EDGES: usize = include!("named_pack_graph_limit.inc");
    let nodes = match tidefs_pool_scan::linux_btrfs_block_nodes(candidate, GRAPH_EDGES)? {
        Some(nodes) => nodes,
        None => {
            let dev = candidate.device().map_err(io::Error::other)?;
            let data = block_path(dev).map(|p| p.canonicalize()).transpose()?;
            let journal = tidefs_pool_scan::linux_pack_external_log_block_node(candidate)?;
            data.into_iter().chain(journal).collect()
        }
    };
    let mut remaining = include!("named_pack_graph_charge_roots.inc")
        .ok_or_else(|| io::Error::other("named-pack block dependency budget exceeded"))?;
    let mut pending = nodes;
    let mut dependencies = HashSet::new();
    while let Some(backing) = pending.pop() {
        if !dependencies.insert(backing.clone()) {
            continue;
        }
        let mut follow = |dependency: PathBuf| -> io::Result<()> {
            remaining = include!("named_pack_graph_charge.inc")
                .ok_or_else(|| io::Error::other("named-pack block dependency budget exceeded"))?;
            pending.push(dependency.canonicalize()?);
            Ok(())
        };
        if backing.join("partition").try_exists()? {
            let parent = backing.parent()
                .ok_or_else(|| io::Error::other("named-pack partition has no block parent"))?;
            follow(parent.to_path_buf())?;
        } else {
            for entry in fs::read_dir(backing.join("slaves"))? {
                follow(entry?.path())?;
            }
            if backing.join("loop").try_exists()? {
                // An anonymous backing filesystem may still depend on this
                // attachment. Do not treat an unknown edge as a leaf.
                let (source, journal) = loop_pack_dependencies(&backing)?;
                let (source, journal) = include!("named_pack_loop_source.inc")
                    .ok_or_else(|| io::Error::other("loop backing has no block device identity"))?;
                follow(source)?;
                if let Some(journal) = journal {
                    follow(journal)?;
                }
            }
        }
    }
    Ok(dependencies)
}

fn block_path(dev: u64) -> Option<PathBuf> {
    let major = libc::major(dev);
    (major != 0).then(|| PathBuf::from(format!("/sys/dev/block/{major}:{}", libc::minor(dev))))
}

fn loop_pack_dependencies(node: &Path) -> io::Result<(u64, Option<PathBuf>)> {
    let name = node.file_name().ok_or_else(|| io::Error::other("loop device has no name"))?;
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(Path::new("/dev").join(name))?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_block_device()
        || block_path(metadata.rdev()).is_none_or(|path| path.canonicalize().ok().as_deref() != Some(node))
    {
        return Err(io::Error::other("loop device identity differs from sysfs"));
    }
    tidefs_pool_scan::linux_loop_pack_dependencies(&file, node)
}
