// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One bounded administrative turn on the original serving volume.
use super::{PoolVolumeBackend, PoolVolumeOwner};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    time::{Duration, Instant},
};
use tidefs_local_object_store::ObjectKey;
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
    pub publication_requires_reopen: bool,
}

pub struct NamedPackControl {
    instance: String,
    tx: SyncSender<Request>,
}

pub(super) struct Request {
    volume: String,
    action: NamedPackAction,
    deadline: Instant,
    reply: mpsc::Sender<Result<NamedPackObservation, String>>,
}

impl NamedPackControl {
    pub fn instance(&self) -> &str { &self.instance }

    pub fn request(&self, volume: &str, action: NamedPackAction, instance: Option<&str>)
        -> Result<NamedPackObservation, String>
    {
        if !include!("named_pack_instance.inc") {
            return Err("stale attachment instance; inspect live local-pack status".into());
        }
        let (reply, result) = mpsc::channel();
        let deadline = Instant::now() + Duration::from_secs(2);
        self.tx.try_send(Request { volume: volume.into(), action, deadline, reply })
            .map_err(|error| match error {
                TrySendError::Full(_) => "live local-pack request slot busy; retry explicitly",
                TrySendError::Disconnected(_) => "attachment no longer serves local-pack requests",
            })?;
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(_) => Err("local-pack result unknown; inspect the same attachment before retrying".into()),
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
        self.named_pack_requests = Some(rx);
        let instance = instance.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Some(NamedPackControl { instance, tx }))
    }

    pub(super) fn service_named_pack_request(&mut self) {
        let Some(Request { volume, action, deadline, reply }) = self.named_pack_requests.as_ref()
            .and_then(|inbox: &Receiver<Request>| inbox.try_recv().ok()) else { return; };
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
                publication_requires_reopen: false,
            };
            match action {
                NamedPackAction::Status => {}
                NamedPackAction::Configure(path) => {
                    runtime.configure_named_pack_directory(&path).map_err(describe)?;
                }
                NamedPackAction::Move(chunk) => {
                    observed.moved = Some(writer.move_named_pack(&mut runtime, chunk).map_err(describe)?);
                }
                NamedPackAction::Coalesce(chunk) => {
                    observed.retirement_candidates = Some(writer.coalesce_named_packs(&mut runtime, chunk).map_err(describe)?);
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
