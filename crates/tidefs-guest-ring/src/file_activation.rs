// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::lookup_reply::{Grant, WorkerLane};
use crate::{
    invalid, FileControlStream, FileExport, FileQueueBases, FileQueueMemory, FileRamWindow,
    FileSetupMessage as Msg, FileVringMessages, Result,
};
use rustix::fs::{fcntl_getfl, OFlags};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::Path,
};
use tidefs_local_member::{AttachedNamespace, DatasetId, MemberIdentity};

/// A supervisor-selected read witness or nonempty edit set on one exact root.
#[derive(Clone, Copy)]
pub enum FileAccess {
    ReadOnly(Option<[u8; 32]>),
    Edit(crate::FileGrants, [u8; 32]),
}
/// Trusted local export selection. No field comes from a control message.
pub struct FileExportConfig<'a> {
    pub path: &'a Path,
    pub member: MemberIdentity,
    pub dataset: DatasetId,
    pub minimum: u64,
    pub guest_open_abi: crate::GuestOpenAbi,
    pub guest_owner: (u32, u32),
    pub max_nodes: usize,
}
#[derive(Default)]
struct Queue {
    num: Option<[u8; 8]>,
    addr: Option<[u8; 40]>,
    base: Option<[u8; 8]>,
    kick: Option<File>,
    call: Option<File>,
    enabled: bool,
    provisional_call: bool,
    error: Option<File>,
    provisional_error: bool,
}
fn install<T>(slot: &mut Option<T>, v: T) -> Result<()> {
    if slot.is_some() {
        return Err(invalid("duplicate file setup resource"));
    }
    *slot = Some(v);
    Ok(())
}
fn need<T>(v: Option<T>) -> Result<T> {
    v.ok_or_else(|| invalid("incomplete file setup"))
}
impl Queue {
    fn ready(&self) -> bool {
        include!("activation-queue.inc")
    }
    fn messages(&self) -> Result<FileVringMessages<'_>> {
        Ok(FileVringMessages {
            num: need(self.num.as_ref())?,
            addr: need(self.addr.as_ref())?,
            base: need(self.base.as_ref())?,
        })
    }
    fn events(self) -> Result<WorkerLane> {
        Ok(WorkerLane {
            error: self.error,
            kick: need(self.kick)?,
            call: need(self.call)?,
        })
    }
}
#[derive(Default)]
struct Pending {
    ram: Option<(File, [u8; 40])>,
    queues: [Queue; 2],
}
impl Pending {
    fn ready(&self) -> bool {
        include!("activation-ready.inc")
    }
    fn queue(&mut self, buf: &[u8]) -> Result<&mut Queue> {
        let i = u32::from_ne_bytes(buf[..4].try_into().unwrap());
        self.queues
            .get_mut(i as usize)
            .ok_or_else(|| invalid("invalid setup queue"))
    }
    fn apply(&mut self, msg: Msg) -> Result<()> {
        match msg {
            Msg::Memory { body, file } => install(&mut self.ram, (file, body)),
            Msg::Num(b) => install(&mut self.queue(&b)?.num, b),
            Msg::Addr(b) => install(&mut self.queue(&b)?.addr, b),
            Msg::Base(b) => install(&mut self.queue(&b)?.base, b),
            Msg::Kick { index, file } => install(&mut self.queues[usize::from(index)].kick, file),
            Msg::ProvisionalCall { index, file } => {
                let q = &mut self.queues[usize::from(index)];
                install(&mut q.call, file)?;
                q.provisional_call = true;
                Ok(())
            }
            Msg::Call { index, file } => {
                let q = &mut self.queues[usize::from(index)];
                if !(include!("preboot-install.inc")) {
                    return Err(invalid("duplicate file setup resource"));
                }
                q.call = Some(file);
                q.provisional_call = false;
                Ok(())
            }
            Msg::ErrorNotifier {
                index,
                file,
                provisional,
            } => {
                let q = &mut self.queues[usize::from(index)];
                if provisional {
                    install(&mut q.error, file)?;
                } else {
                    if !(include!("preboot-error-install.inc")) {
                        return Err(invalid("duplicate file error notifier"));
                    }
                    q.error = Some(file);
                }
                q.provisional_error = provisional;
                Ok(())
            }
            Msg::Enable { index, enabled } => {
                self.queues[usize::from(index)].enabled = enabled;
                Ok(())
            }
        }
    }
    fn bind(
        self,
        approved: &File,
        window: FileRamWindow,
    ) -> Result<(FileQueueMemory, WorkerLane, WorkerLane)> {
        let (file, body) = need(self.ram)?;
        let trusted = approved.metadata()?;
        let got = file.metadata()?;
        if (trusted.dev(), trusted.ino()) != (got.dev(), got.ino()) {
            return Err(invalid("unexpected guest RAM object"));
        }
        let [h, r] = self.queues;
        let mem = FileQueueMemory::from_vhost_user_ram(
            file,
            window,
            &body,
            [h.messages()?, r.messages()?],
        )?;
        let h = h.events()?;
        let r = r.events()?;
        let mut ids = Vec::with_capacity(6);
        for fd in [&h.kick, &h.call, &r.kick, &r.call]
            .into_iter()
            .chain(h.error.as_ref())
            .chain(r.error.as_ref())
        {
            let id = event_id(fd)?;
            if ids.contains(&id) {
                return Err(invalid("aliased file event counters"));
            }
            ids.push(id);
        }
        mem.initial_cursors()?;
        Ok((mem, h, r))
    }
}
// Check the open kernel objects, not the process-local descriptor numbers.
// A trusted Linux procfs and dedicated eventfds remain setup requirements.
pub(crate) fn event_id(file: &File) -> Result<u64> {
    let fd = file.as_raw_fd();
    if !fcntl_getfl(file)?.contains(OFlags::NONBLOCK)
        || fs::read_link(format!("/proc/self/fd/{fd}"))? != Path::new("anon_inode:[eventfd]")
    {
        return Err(invalid("expected nonblocking eventfd"));
    }
    let mut info = String::new();
    File::open(format!("/proc/self/fdinfo/{fd}"))?
        .take(1025)
        .read_to_string(&mut info)?;
    if info.len() > 1024 {
        return Err(invalid("unexpected eventfd info"));
    }
    let mut id = None;
    let mut counter = false;
    for line in info.lines() {
        if let Some(v) = line.strip_prefix("eventfd-id:") {
            id = v.trim().parse().ok();
        }
        if let Some(v) = line.strip_prefix("eventfd-semaphore:") {
            counter = v.trim() == "0";
        }
    }
    if !counter {
        return Err(invalid("expected counter-mode eventfd"));
    }
    id.ok_or_else(|| invalid("missing eventfd identity"))
}
/// Serve one fresh peer on a blocking stream. The caller authorizes the peer,
/// RAM object and window. A shorter socket timeout tightens the shared
/// negotiation deadline. EOF before activation drops the partial setup. Once
/// active, disable or GET_VRING_BASE stops the named queue. After DESTROY and the final cursor reply, a bounded socket-only
/// cleanup can discard one last call notifier per queue. Restart requires
/// a fresh attachment.
pub fn serve_authorized_file_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::ReadOnly(None),
    )
}
/// Combine only the supervisor-selected operations on one exact root.
/// No grant comes from the vhost peer, and empty grants never take writer custody.
pub fn serve_authorized_edits_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    grants: crate::FileGrants,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(grants, digest),
    )
}
/// Clocked-file variant of supervisor-authorized edits. Negotiate the same
/// memory window, rings and eventfds before opening the selected member.
pub fn serve_authorized_edits_peer_with_file_port(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: crate::FilePortExportConfig<'_>,
    port: Box<dyn tidefs_local_member::FileJoinPort>,
) -> Result<Option<FileQueueBases>> {
    activate_with(peer, approved_ram, window, |memory| {
        FileExport::open_with_file_port(config, memory, port)
    })
}
/// Permit a new root entry for an already referenced, linked regular inode.
pub fn serve_authorized_link_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(Grant::LINK, digest),
    )
}
/// Explicit supervisor authorization for unlink in the selected canonical root.
/// The peer cannot request this mode; the read-only entry point never sets it.
pub fn serve_authorized_unlink_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(Grant::UNLINK, digest),
    )
}
/// The supervisor grants rename, not unlink, create, or file writes.
pub fn serve_authorized_rename_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(Grant::RENAME, digest),
    )
}
/// Bound regular-file writes, with no permission to edit directory entries.
pub fn serve_authorized_write_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(Grant::WRITE, digest),
    )
}
/// Permit explicit size changes on live writable handles, not data writes.
pub fn serve_authorized_resize_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    digest: [u8; 32],
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        approved_ram,
        window,
        config,
        FileAccess::Edit(Grant::RESIZE, digest),
    )
}
pub fn serve_with_access(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    config: FileExportConfig<'_>,
    access: FileAccess,
) -> Result<Option<FileQueueBases>> {
    if matches!(access, FileAccess::Edit(Grant::READ_ONLY, _)) {
        return Err(invalid("no file edit granted"));
    }
    activate_with(peer, approved_ram, window, |memory| {
        let (view, grants) = match access {
            FileAccess::ReadOnly(expected_digest) => (
                AttachedNamespace::read_only(
                    config.path,
                    config.member,
                    config.dataset,
                    tidefs_local_member::RootExpectation {
                        minimum_generation: config.minimum,
                        expected_digest,
                    },
                ),
                Grant::READ_ONLY,
            ),
            FileAccess::Edit(grants, digest) => (
                AttachedNamespace::writable_exact(
                    config.path,
                    config.member,
                    config.dataset,
                    config.minimum,
                    digest,
                ),
                grants,
            ),
        };
        let export = FileExport::from_namespace(
            view.map_err(io::Error::other)?,
            config.guest_owner,
            grants,
            config.max_nodes,
            memory,
        );
        Ok(export.with_guest_open_abi(config.guest_open_abi))
    })
}
/// A negotiated, authorized pair of rings. No namespace is opened until
/// setup has accepted the peer, memory and event objects.
pub struct BoundFilePeer {
    memory: FileQueueMemory,
    hiprio: WorkerLane,
    requests: WorkerLane,
    socket: UnixStream,
}

impl BoundFilePeer {
    /// A private stop eventfd is never a guest-selected notifier. This
    /// method consumes the mapping and ends the synchronous worker before
    /// returning; a caller may then start grant handback.
    pub fn serve<N: crate::FileNamespace>(
        self,
        view: N,
        guest_owner: (u32, u32),
        grants: crate::FileGrants,
        max_nodes: usize,
        abi: crate::GuestOpenAbi,
        stop: &File,
    ) -> Result<FileQueueBases> {
        self.check_stop(stop)?;
        let Self {
            memory,
            hiprio,
            requests,
            socket,
        } = self;
        FileExport::from_namespace(view, guest_owner, grants, max_nodes, memory)
            .with_guest_open_abi(abi)
            .run_on_control(hiprio, requests, &socket, Some(stop))
    }

    /// Run one synchronous FUSE dispatcher over the authorized memory.
    /// The callback owns packet bytes only. Return drops all mappings.
    /// Success requires FUSE_DESTROY and both final queue cursors. A control
    /// disconnect or external stop is not a clean handback.
    pub fn serve_frames(
        self,
        dispatch: impl FnMut(&[u8], bool, usize) -> Result<Vec<u8>>,
        stop: &File,
    ) -> Result<FileQueueBases> {
        self.check_stop(stop)?;
        let Self {
            memory,
            hiprio,
            requests,
            socket,
        } = self;
        crate::lookup_reply::FramedFileExport::new(memory, dispatch)
            .run_on_control(hiprio, requests, &socket, stop)
    }

    fn check_stop(&self, stop: &File) -> Result<()> {
        let Self {
            hiprio, requests, ..
        } = self;
        let id = event_id(stop)?;
        for fd in [&hiprio.kick, &hiprio.call, &requests.kick, &requests.call]
            .into_iter()
            .chain(hiprio.error.as_ref())
            .chain(requests.error.as_ref())
        {
            if event_id(fd)? == id {
                return Err(invalid("stop event aliases a guest notifier"));
            }
        }
        Ok(())
    }
}

pub fn bind_file_peer(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
) -> Result<Option<BoundFilePeer>> {
    let mut control = FileControlStream::from_authorized_peer(peer);
    let mut pending = Pending::default();
    while !pending.ready() {
        let Some(message) = control.next_setup()? else {
            return Ok(None);
        };
        pending.apply(message)?;
    }
    let socket = control.into_socket()?;
    let (memory, hiprio, requests) = pending.bind(approved_ram, window)?;
    Ok(Some(BoundFilePeer {
        memory,
        hiprio,
        requests,
        socket,
    }))
}

fn activate_with<N: crate::FileNamespace>(
    peer: UnixStream,
    approved_ram: &File,
    window: FileRamWindow,
    open: impl FnOnce(FileQueueMemory) -> Result<FileExport<N>>,
) -> Result<Option<FileQueueBases>> {
    let Some(BoundFilePeer {
        memory,
        hiprio,
        requests,
        socket,
    }) = bind_file_peer(peer, approved_ram, window)?
    else {
        return Ok(None);
    };
    Ok(Some(
        open(memory)?.run_on_control(hiprio, requests, &socket, None)?,
    ))
}
