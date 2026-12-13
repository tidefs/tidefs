// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::path::Path;
use tidefs_local_member::{AttachedNamespace, DatasetId, Error, MemberIdentity, RootExpectation};

#[cfg(target_os = "linux")]
#[path = "file_worker.rs"]
mod worker;
#[cfg(target_os = "linux")]
pub use worker::FileQueueEvents;
#[cfg(target_os = "linux")]
pub(crate) use worker::WorkerLane;

#[cfg(target_os = "linux")]
#[path = "file_dispatch.rs"]
mod dispatch;
#[cfg(target_os = "linux")]
pub(crate) use dispatch::FramedFileExport;

#[path = "file_init.rs"]
mod init;

#[path = "root_getattr.rs"]
mod root_getattr;

#[path = "file_attr.rs"]
mod file_attr;

#[path = "file_handles.rs"]
mod file_handles;
pub use file_handles::GuestOpenAbi;

#[path = "file_directory.rs"]
mod directory;
#[path = "file_read.rs"]
mod file_read;

#[path = "file_seek.rs"]
mod file_seek;

#[cfg(any(test, target_os = "linux"))]
#[path = "file_vhost.rs"]
mod vhost;
#[cfg(target_os = "linux")]
pub use vhost::{FileRamWindow, FileVringMessages};

/// Initial split-ring bases selected at queue setup, not read from guest memory.
/// Nonzero bases do not restore an old attachment's lookup references.
#[derive(Default)]
pub struct FileQueueBases {
    pub requests: u16,
    pub hiprio: u16,
}

fn with_saved_cursor(saved: &mut u16, run: impl FnOnce(u16) -> Result<u16>) -> Result<u16> {
    include!("file-queue-resume.inc")
}

struct FileRing {
    layout: Layout,
    tables: [Range<usize>; 3],
    base: u16,
}

/// The two rings share one authorized, fixed region. Construct this once after
/// negotiating both layouts. The VMM must not resize or reassign the backing.
pub struct FileQueueMemory {
    map: MmapRegion<()>,
    guest_base: u64,
    requests: FileRing,
    hiprio: FileRing,
}
impl FileQueueMemory {
    pub(crate) fn initial_cursors(&self) -> Result<()> {
        for ring in [&self.requests, &self.hiprio] {
            if index(&self.map, ring.layout.used + 2)? != ring.base {
                return Err(invalid("initial used index disagrees with queue base"));
            }
        }
        Ok(())
    }
    pub fn new(
        map: MmapRegion<()>,
        guest_base: u64,
        requests: Layout,
        hiprio: Layout,
        bases: FileQueueBases,
    ) -> Result<Self> {
        guest_base
            .checked_add(map.size() as u64)
            .ok_or_else(|| invalid("guest memory extent wraps"))?;
        let (requests, hiprio) = file_rings(map.size(), requests, hiprio, bases)?;
        Ok(Self {
            map,
            guest_base,
            requests,
            hiprio,
        })
    }
}

fn file_rings(
    size: usize,
    requests: Layout,
    hiprio: Layout,
    bases: FileQueueBases,
) -> Result<(FileRing, FileRing)> {
    let ring = |layout: Layout, base| -> Result<FileRing> {
        Ok(FileRing {
            tables: layout.tables(size)?,
            layout,
            base,
        })
    };
    let requests = ring(requests, bases.requests)?;
    let hiprio = ring(hiprio, bases.hiprio)?;
    if requests
        .tables
        .iter()
        .any(|a| hiprio.tables.iter().any(|b| overlaps(a, b)))
    {
        return Err(invalid("ordinary and hiprio tables overlap"));
    }
    Ok((requests, hiprio))
}

/// A completed hiprio visit may precede an ordinary queue error. Neither an
/// error nor a returned cursor is a promise that an uncertain store was undone.
#[must_use]
#[derive(Debug)]
pub struct FileTurn {
    pub hiprio: u16,
    pub requests: io::Result<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionPhase {
    Pending,
    Ready,
    Destroyed,
}

#[path = "file_grants.rs"]
mod file_grants;
pub use file_grants::FileGrants;
pub(crate) use FileGrants as Grant;
#[derive(Clone, Copy)]
struct Persona {
    owner: (u32, u32),
    grant: Grant,
}

#[path = "file_create.rs"]
mod file_create;
#[path = "file_link.rs"]
mod file_link;
#[path = "file_rename.rs"]
mod file_rename;
#[path = "file_resize.rs"]
mod file_resize;
#[path = "file_write.rs"]
mod file_write;

/// Trusted selection for a guest queue backed by a private synchronous file
/// port. No request or vhost-user control message selects these fields.
pub struct FilePortExportConfig<'a> {
    pub path: &'a Path,
    pub member: MemberIdentity,
    pub dataset: DatasetId,
    pub root: tidefs_local_member::RootStamp,
    pub grants: FileGrants,
    pub guest_owner: (u32, u32),
    pub guest_open_abi: GuestOpenAbi,
    pub max_nodes: usize,
}
/// One locked dataset and one guest attachment's lookup counts. `open` is read-only. The
/// guest uid/gid select an export persona, never credentials on the host.
pub struct FileExport<N = AttachedNamespace> {
    view: N,
    persona: Persona,
    live: Option<(MmapRegion<()>, lookup::Ledger)>,
    phase: SessionPhase,
    handles: file_handles::Handles,
    guest_base: u64,
    requests: FileRing,
    hiprio: FileRing,
}
/// Compatibility name for the read-only constructor. Mutable exports can only
/// be activated through the separate supervisor-authorized entry point.
pub type ReadOnlyFileExport = FileExport;
impl FileExport {
    pub fn open(
        path: &Path,
        member: MemberIdentity,
        dataset: DatasetId,
        expectation: impl Into<RootExpectation>,
        guest_owner: (u32, u32),
        max_nodes: usize,
        memory: FileQueueMemory,
    ) -> std::result::Result<Self, Error> {
        Ok(Self::from_namespace(
            AttachedNamespace::read_only(path, member, dataset, expectation)?,
            guest_owner,
            Grant::READ_ONLY,
            max_nodes,
            memory,
        ))
    }
    /// Bind one prevalidated queue pair and one exact filesystem root. Refused
    /// queue bases or empty edit grants must not acquire member ownership.
    pub fn open_with_file_port(
        config: FilePortExportConfig<'_>,
        memory: FileQueueMemory,
        port: Box<dyn tidefs_local_member::FileJoinPort>,
    ) -> Result<Self> {
        if config.grants == Grant::READ_ONLY {
            return Err(invalid("no file edit granted"));
        }
        memory.initial_cursors()?;
        let view = AttachedNamespace::writable_exact_with_file_port(
            config.path,
            config.member,
            config.dataset,
            config.root,
            port,
        )
        .map_err(io::Error::other)?;
        Ok(Self::from_namespace(
            view,
            config.guest_owner,
            config.grants,
            config.max_nodes,
            memory,
        )
        .with_guest_open_abi(config.guest_open_abi))
    }
}
impl<N: FileNamespace> FileExport<N> {
    pub(crate) fn from_namespace(
        view: N,
        guest_owner: (u32, u32),
        grant: Grant,
        max_nodes: usize,
        memory: FileQueueMemory,
    ) -> Self {
        Self {
            view,
            persona: Persona {
                owner: guest_owner,
                grant,
            },
            live: Some((memory.map, lookup::Ledger::new(max_nodes))),
            phase: SessionPhase::Pending,
            handles: Default::default(),
            guest_base: memory.guest_base,
            requests: memory.requests,
            hiprio: memory.hiprio,
        }
    }
    pub(crate) fn with_guest_open_abi(mut self, abi: GuestOpenAbi) -> Self {
        self.handles.abi = abi;
        self
    }
    /// Attempt at most one head from each queue. An outer error means the
    /// hiprio visit failed and the ordinary queue was not visited. Both
    /// returned cursors are stop positions, including when a queue was empty.
    pub fn service_turn(&mut self) -> Result<FileTurn> {
        include!("file-service-turn.inc")
    }
    fn step_lookup(&mut self) -> Result<u16> {
        let mut phase = self.phase;
        let cursor = visit(
            &mut self.live,
            self.guest_base,
            &mut self.requests,
            &self.hiprio.tables,
            |b, head, credits, peer| match phase {
                SessionPhase::Pending => self.view.publication().publish(|| {
                    if init::serve(b, head, peer)? {
                        phase = SessionPhase::Ready;
                    }
                    Ok(())
                }),
                SessionPhase::Ready => match spans(b, head, peer, 2..=file_rename::MAX_ARG)? {
                    Frame::WithArgument(chain) => ordinary(
                        b,
                        head,
                        &mut self.view,
                        self.persona,
                        credits,
                        chain,
                        &mut self.handles,
                    ),
                    Frame::HeaderOnly { header, reply } => {
                        self.view
                            .publication()
                            .publish(|| destroy(b, head, header.start, reply.start))?;
                        phase = SessionPhase::Destroyed;
                        Ok(())
                    }
                },
                SessionPhase::Destroyed => Err(invalid("FUSE session destroyed")),
            },
        )?;
        // Commit INIT or DESTROY only after the queue stops cleanly.
        // Empty visits preserve the phase and the saved cursors.
        if self.phase != SessionPhase::Destroyed && phase == SessionPhase::Destroyed {
            self.handles = Default::default();
            if let Some((_, credits)) = &mut self.live {
                *credits = lookup::Ledger::new(0);
            }
        }
        self.phase = phase;
        Ok(cursor)
    }
    fn step_forget(&mut self) -> Result<u16> {
        visit(
            &mut self.live,
            self.guest_base,
            &mut self.hiprio,
            &self.requests.tables,
            |b, head, credits, peer| {
                if self.phase != SessionPhase::Ready {
                    return Err(invalid("FORGET outside ready session"));
                }
                self.view
                    .publication()
                    .publish(|| forget::apply_one(b, head, credits, peer))
            },
        )
    }
}

fn visit<C>(
    live: &mut Option<(MmapRegion<()>, C)>,
    guest_base: u64,
    ring: &mut FileRing,
    peer: &[Range<usize>],
    serve: impl FnOnce(&Bound, u16, &mut C, &[Range<usize>]) -> Result<()>,
) -> Result<u16> {
    with_saved_cursor(&mut ring.base, |base| {
        let (mem, _) = live.as_ref().ok_or_else(lookup::closed)?;
        if index(mem, ring.layout.used + 2)? != base {
            return Err(invalid("cannot resume inflight requests"));
        }
        // Transfer both resources to the synchronous turn. Only a clean stop
        // returns the same map and ledger. Err and unwind leave no live pin.
        let (mem, mut credits) = live.take().expect("live attachment");
        let bound = Bound {
            guest_base,
            mem,
            layout: ring.layout,
            tables: ring.tables.clone(),
            cursor: base,
        };
        let stopped = with_bound(bound, |mut queue| {
            queue.with_head(|b, h| serve(b, h, &mut credits, peer))?;
            queue.take_stopped()
        })??;
        *live = Some((stopped.mem, credits));
        Ok(stopped.cursor)
    })
}

#[path = "file_spans.rs"]
mod file_spans;
use file_spans::{spans, Frame};

struct Output<'a> {
    mem: &'a MmapRegion<()>,
    header_at: usize,
    body_ranges: &'a [Range<usize>],
    capacity: usize,
    unique: u64,
}
impl Output<'_> {
    fn header(&self, written: u32, errno: i32) -> Result<()> {
        let mut h = [0; 16];
        h[..4].copy_from_slice(&written.to_le_bytes());
        h[4..8].copy_from_slice(&(-errno).to_le_bytes());
        h[8..].copy_from_slice(&self.unique.to_le_bytes());
        self.mem
            .as_volatile_slice()
            .write_slice(&h, self.header_at)
            .map_err(io::Error::other)
    }
    fn entry(&self, entry: [u8; 128]) -> Result<()> {
        self.body(&entry)
    }
    fn body(&self, mut bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.capacity {
            return Err(invalid("response exceeds saved body capacity"));
        }
        let mem = self.mem.as_volatile_slice();
        for range in self.body_ranges {
            if bytes.is_empty() {
                break;
            }
            let take = include!("scatter-take.inc");
            let (prefix, rest) = bytes.split_at(take);
            mem.write_slice(prefix, range.start)
                .map_err(io::Error::other)?;
            bytes = rest;
        }
        Ok(())
    }
}

fn destroy(b: &Bound, head: u16, header: usize, reply: usize) -> Result<()> {
    let mut raw = [0; 40];
    b.mem
        .as_volatile_slice()
        .read_slice(&mut raw, header)
        .map_err(io::Error::other)?;
    let size = u32::from_le_bytes(raw[..4].try_into().unwrap());
    let opcode = u32::from_le_bytes(raw[4..8].try_into().unwrap());
    let unique = u64::from_le_bytes(raw[8..16].try_into().unwrap());
    let node = u64::from_le_bytes(raw[16..24].try_into().unwrap());
    let ext = u16::from_le_bytes(raw[36..38].try_into().unwrap());
    if !(include!("destroy-header.inc")) {
        return Err(invalid("expected header-only DESTROY"));
    }
    let out = Output {
        mem: &b.mem,
        unique,
        header_at: reply,
        body_ranges: &[],
        capacity: 0,
    };
    let used = UsedElement { b, head };
    let errno = 0;
    include!("lookup-negative.inc")
}

fn ordinary(
    b: &Bound,
    head: u16,
    view: &mut impl FileNamespace,
    persona: Persona,
    credits: &mut lookup::Ledger,
    chain: file_spans::Chain,
    handles: &mut file_handles::Handles,
) -> Result<()> {
    let permit = view.publication();
    let owner = persona.owner;
    let [hdr, input, reply] = &chain.prefix;
    let mem = b.mem.as_volatile_slice();
    let mut h = [0; 40];
    mem.read_slice(&mut h, hdr.start)
        .map_err(io::Error::other)?;
    let word = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let unique = wide(8);
    if word(0) as usize != 40 + input.len() + chain.payload_len
        || (word(4) != 16 && chain.payload_len != 0)
        || unique == 0
        || unique >> 63 != 0
        || h[36..38] != [0; 2]
    {
        return Err(invalid("invalid ordinary header"));
    }
    let out = Output {
        mem: &b.mem,
        header_at: reply.start,
        body_ranges: &chain.body,
        capacity: chain.capacity,
        unique,
    };
    let used = UsedElement { b, head };
    let request_owner = (word(24), word(28));
    let node = wide(16);
    // Both destinations and the header have been snapshotted. Choose the
    // operation from those same bytes; incompatible sizes are never writable.
    if !matches!(word(4), 15 | 22 | 23 | 28) && chain.body.len() > 1 {
        return Err(invalid("unsupported segmented reply"));
    }
    match (word(4), input.len(), chain.capacity) {
        (35, 1..=272, 144) => {
            let mut raw = [0; 272];
            let arg = &mut raw[..input.len()];
            mem.read_slice(arg, input.start).map_err(io::Error::other)?;
            return match file_create::apply(
                view,
                handles,
                credits,
                persona,
                request_owner,
                node,
                arg,
            ) {
                Ok(bytes) => {
                    let written = 160;
                    let errno = 0;
                    permit.publish(|| include!("read-data.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (13, 1..=264, 128) => {
            let mut raw = [0; 264];
            let arg = &mut raw[..input.len()];
            mem.read_slice(arg, input.start).map_err(io::Error::other)?;
            return match file_link::apply(view, credits, persona, request_owner, node, arg) {
                Ok(entry) => {
                    let errno = 0;
                    permit.publish(|| include!("lookup-positive.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (16, 40, 8) => {
            let mut raw = [0; 40];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let mut payload = Vec::with_capacity(chain.payload_len);
            for r in &chain.payload {
                let start = payload.len();
                payload.resize(start + r.len(), 0);
                mem.read_slice(&mut payload[start..], r.start)
                    .map_err(io::Error::other)?;
            }
            return match file_write::apply(
                view,
                handles,
                persona,
                request_owner,
                node,
                &raw,
                &payload,
            ) {
                Ok(n) => {
                    let mut bytes = [0; 8];
                    bytes[..4].copy_from_slice(&n.to_le_bytes());
                    let written = 24;
                    let errno = 0;
                    permit.publish(|| include!("read-data.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (12 | 45, _, 0) => {
            let mut raw = [0; file_rename::MAX_ARG];
            let arg = &mut raw[..input.len()];
            mem.read_slice(arg, input.start).map_err(io::Error::other)?;
            let errno = file_rename::apply(view, persona, request_owner, node, word(4), arg);
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (10, 2..=256, 0) => {
            // Snapshot the full name before any mutation; do not re-read guest memory.
            let mut raw = [0; 256];
            let arg = &mut raw[..input.len()];
            mem.read_slice(arg, input.start).map_err(io::Error::other)?;
            let errno = unlink(view, persona, request_owner, node, arg);
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (17, 0, 80) => {
            return match include!("statfs-query.inc") {
                Ok(space) => {
                    let bytes = include!("statfs-body.inc");
                    let written = 96;
                    let errno = 0;
                    permit.publish(|| include!("read-data.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (22, 9..=264, capacity) | (23, 8, capacity) => {
            // Linux packs fuse_getxattr_in and the optional NUL-terminated
            // name together. Decode both from one bounded snapshot.
            let mut raw = [0; 264];
            let arg = &mut raw[..input.len()];
            mem.read_slice(arg, input.start).map_err(io::Error::other)?;
            let size = u32::from_le_bytes(arg[..4].try_into().unwrap()) as usize;
            let padding = u32::from_le_bytes(arg[4..8].try_into().unwrap());
            let refused: Option<i32> = include!("listxattr-gate.inc");
            let answer: std::result::Result<Option<[u8; 8]>, i32> = if let Some(errno) = refused {
                Err(errno)
            } else {
                let mut valid_node = || match std::num::NonZeroU64::new(node) {
                    Some(_) if node == 1 => view.check_directory().is_ok(),
                    Some(n) => view.check_file(n).is_ok(),
                    None => false,
                };
                if word(4) == 22 {
                    let name = &arg[8..];
                    let error: Option<i32> = include!("getxattr-key.inc");
                    Err(error.unwrap_or_else(|| {
                        let valid = valid_node();
                        include!("getxattr-absent.inc")
                    }))
                } else {
                    let valid = valid_node();
                    include!("listxattr-answer.inc")
                }
            };
            return match answer {
                Ok(Some(bytes)) => {
                    let written = 24;
                    let errno = 0;
                    permit.publish(|| include!("read-data.inc"))
                }
                Ok(None) => {
                    let errno = 0;
                    permit.publish(|| include!("lookup-negative.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (46, 24, 8) => {
            let mut raw = [0; 24];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            return match file_seek::position(view, handles, owner, request_owner, node, &raw) {
                Ok(offset) => {
                    let bytes = offset.to_le_bytes();
                    let written = 24;
                    let errno = 0;
                    permit.publish(|| include!("read-data.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (15 | 28, 40, capacity) => {
            let mut raw = [0; 40];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let read = file_read::Read::decode(&raw);
            if read.size as usize != capacity {
                return Err(invalid("READ capacity differs from requested size"));
            }
            let result = if word(4) == 28 {
                directory::read(handles, owner, request_owner, node, &raw).and_then(|bytes| {
                    view.check_directory_stream().map_err(|_| 5)?;
                    Ok(bytes)
                })
            } else {
                read.fetch(view, handles, persona, request_owner, node)
            };
            return match result {
                Ok(bytes) => {
                    let written = 16 + bytes.len() as u32;
                    let errno = 0;
                    if bytes.is_empty() {
                        permit.publish(|| include!("read-empty.inc"))
                    } else {
                        permit.publish(|| include!("read-data.inc"))
                    }
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (14 | 27, 8, 16) => {
            let mut raw = [0; 8];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let flags = u32::from_le_bytes(raw[..4].try_into().unwrap());
            let extra = u32::from_le_bytes(raw[4..].try_into().unwrap());
            let is_dir = word(4) == 27;
            let opened = if is_dir {
                handles.open_dir(owner, request_owner, node, flags, extra, || {
                    view.entries().map_err(|_| 5)
                })
            } else {
                handles
                    .open(
                        persona,
                        request_owner,
                        node,
                        flags,
                        extra,
                        credits.count(node),
                    )
                    .and_then(|fh| {
                        let n = std::num::NonZeroU64::new(node).ok_or(5)?;
                        if view.check_open_file(n).is_ok() {
                            Ok(fh)
                        } else {
                            handles.release(node, fh)?;
                            Err(5)
                        }
                    })
            };
            match opened {
                Ok(fh) => {
                    let mut body = [0; 16];
                    body[..8].copy_from_slice(&fh.to_le_bytes());
                    body[8] = u8::from(!is_dir);
                    let errno = 0;
                    return permit.publish(|| include!("open-positive.inc"));
                }
                Err(errno) => return permit.publish(|| include!("lookup-negative.inc")),
            }
        }
        (50, 8, 0) => {
            // SYNCFS names the root, not an open file or directory handle.
            let mut raw = [0; 8];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let padding = u64::from_le_bytes(raw);
            let errno = include!("syncfs-status.inc");
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (20 | 30, 16, 0) => {
            // Both paths check the handle kind. Only the immutable path may
            // acknowledge sync without consulting the storage backend.
            let mut raw = [0; 16];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let fh = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let flags = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            let padding = u32::from_le_bytes(raw[12..].try_into().unwrap());
            let held = include!("sync-held.inc");
            let read_only = !view.is_writable();
            let errno = if read_only {
                include!("fsync-status.inc")
            } else if let Some(errno) = include!("edit-sync-gate.inc") {
                errno
            } else {
                let file = if word(4) == 30 {
                    None
                } else {
                    std::num::NonZeroU64::new(node)
                };
                match view.barrier(file) {
                    Ok(_) => 0,
                    Err(_) => 5,
                }
            };
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (25, 24, 0) => {
            // No writeback or POSIX locks. The lock-owner token is opaque;
            // FLUSH neither consumes a lookup reference nor releases the handle.
            let mut raw = [0; 16];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let fh = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let reserved = raw[8..16] != [0; 8];
            let held = handles.holds(node, fh);
            let errno = include!("flush-status.inc");
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (18 | 29, 24, 0) => {
            let mut raw = [0; 24];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let fh = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let flags = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            let special = u32::from_le_bytes(raw[12..16].try_into().unwrap());
            let errno = if word(4) == 29 {
                if request_owner != owner {
                    13
                } else if flags & !handles.dir_mask() != 0 || special != 0 {
                    95
                } else {
                    handles.release_dir(node, fh).err().unwrap_or(0)
                }
            } else {
                let access = handles.access_flags(flags, persona.grant);
                if special != 0
                    || access > 2
                    || (!persona.grant.writable_open() && handles.abi.normalize(flags, false) != 0)
                {
                    95
                } else if handles.mode(node, fh) != Some(access) {
                    9
                } else {
                    handles.release(node, fh).err().unwrap_or(0)
                }
            };
            return permit.publish(|| include!("lookup-negative.inc"));
        }
        (4, 88, 104) => {
            let mut raw = [0; 88];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            return match file_resize::apply(view, handles, persona, request_owner, node, &raw) {
                Ok(body) => {
                    let errno = 0;
                    permit.publish(|| include!("attr-positive.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (3, 16, 104) => {
            let mut raw = [0; 16];
            mem.read_slice(&mut raw, input.start)
                .map_err(io::Error::other)?;
            let flags = u32::from_le_bytes(raw[..4].try_into().unwrap());
            let body = if node == 1 {
                root_getattr::observe(view, persona, request_owner, node, flags)
            } else {
                let fh = u64::from_le_bytes(raw[8..16].try_into().unwrap());
                file_attr::observe(
                    view,
                    persona,
                    request_owner,
                    node,
                    (flags, fh),
                    credits,
                    handles,
                )
            };
            return match body {
                Ok(body) => {
                    let errno = 0;
                    permit.publish(|| include!("attr-positive.inc"))
                }
                Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
            };
        }
        (1, 2..=256, 128) => (),
        _ => return Err(invalid("unsupported ordinary request shape")),
    }
    let mut buf = [0; 256];
    let name_bytes = &mut buf[..input.len()];
    mem.read_slice(name_bytes, input.start)
        .map_err(io::Error::other)?;
    let name = name_bytes
        .strip_suffix(&[0])
        .ok_or_else(|| invalid("unterminated lookup name"))?;
    // These are Linux wire errno values, independent of the backend host OS.
    let resolved = (|| {
        if request_owner != owner {
            return Err(13);
        }
        if node != 1 {
            return Err(20);
        }
        let file = view.lookup_entry(name).map_err(|e| match e {
            Error::NameNotFound => 2,
            Error::InvalidName => 22,
            _ => 5,
        })?;
        let id = file.inode.get();
        let entry = file_attr::entry(id, file.size, file.links, persona);
        Ok((id, entry))
    })();
    match include!("lookup-prepare.inc") {
        Ok(entry) => {
            let errno = 0;
            permit.publish(|| include!("lookup-positive.inc"))
        }
        Err(errno) => permit.publish(|| include!("lookup-negative.inc")),
    }
}

fn unlink(
    view: &mut impl FileNamespace,
    persona: Persona,
    request_owner: (u32, u32),
    node: u64,
    arg: &[u8],
) -> i32 {
    let owner = persona.owner;
    if let Some(errno) = include!("unlink-gate.inc") {
        return errno;
    }
    if !persona.grant.permits(Grant::UNLINK) {
        return 1;
    }
    let Some(name) = arg.strip_suffix(&[0]) else {
        return 22;
    };
    match view.unlink(name) {
        Ok(()) => 0,
        Err(Error::NameNotFound) => 2,
        Err(Error::InvalidName) => 22,
        Err(Error::NoSpace) => 28,
        Err(_) => 5,
    }
}

#[cfg(test)]
mod unlink_tests {
    use super::*;
    use tidefs_local_member::{LocalPool, LABEL_AREA_BYTES};
    #[test]
    fn refuse_before_mutation_and_require_exact_takeover() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let fs = DatasetId([3; 16]);
        let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
        p.create_filesystem(fs).unwrap();
        p.create_file(fs, b"other", b"keep").unwrap();
        let tip = p.view().unwrap().stamp();
        drop(p);
        let before = std::fs::read(&path).unwrap();
        let mut wrong = tip.digest;
        wrong[0] ^= 1;
        assert!(matches!(
            AttachedNamespace::writable_exact(&path, id, fs, 0, wrong),
            Err(Error::RootDigestMismatch)
        ));
        let owner = (1000, 100);
        let mut ro = AttachedNamespace::read_only(&path, id, fs, 0).unwrap();
        assert_eq!(
            unlink(
                &mut ro,
                Persona {
                    owner,
                    grant: Grant::READ_ONLY
                },
                owner,
                1,
                b"other\0"
            ),
            30
        );
        drop(ro);
        assert!(std::fs::read(&path).unwrap() == before);
        let mut rw = AttachedNamespace::writable_exact(&path, id, fs, 0, tip.digest).unwrap();
        let attached = std::fs::read(&path).unwrap();
        for (creds, node, name, want) in [
            ((0, 100), 1, b"other\0".as_slice(), 13),
            ((1000, 0), 1, b"other\0", 13),
            (owner, 2, b"other\0", 20),
            (owner, 1, b"other", 22),
            (owner, 1, b"other\0x\0", 22),
            (owner, 1, b"../other\0", 22),
            (owner, 1, b"..\0", 22),
            (owner, 1, b"missing\0", 2),
        ] {
            assert_eq!(
                unlink(
                    &mut rw,
                    Persona {
                        owner,
                        grant: Grant::UNLINK
                    },
                    creds,
                    node,
                    name
                ),
                want
            );
        }
        assert!(std::fs::read(&path).unwrap() == attached);
        let n = rw.lookup(b"other").unwrap();
        assert_eq!(rw.read(n, 0, 4).unwrap(), b"keep");
    }
}
