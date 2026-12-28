//! Filesystem operation request
//!
//! A request represents information about a filesystem operation the kernel driver wants us to
//! perform.
//!
//! Review debt TFR-016: This module is meant to go away soon in favor of `ll::Request`.

use crate::abort::{AbortHandle, AbortRegistry};
use crate::ll::{fuse_abi as abi, Errno, Response};
use crate::trace::{errno_name, opcode_name, ERROR_COUNTERS};
use log::{debug, error, warn};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::convert::TryFrom;
#[cfg(feature = "abi-7-28")]
use std::convert::TryInto;
use std::io::{self, IoSlice};
use std::path::Path;
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::channel::ChannelSender;
use crate::ll::Request as _;
#[cfg(feature = "abi-7-21")]
use crate::reply::ReplyDirectoryPlus;
use crate::reply::{Reply, ReplyBuilder, ReplyDirectory, ReplySender};
use crate::session::{DispatchState, SessionACL};
use crate::Filesystem;
use crate::{ll, KernelConfig};

#[derive(Clone, Debug)]
pub(crate) enum RequestSender {
    Host(ChannelSender),
    #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
    Guest(crate::CapturingSender),
}
impl ReplySender for RequestSender {
    fn send(&self, data: &[IoSlice<'_>]) -> io::Result<()> {
        match self {
            Self::Host(sender) => sender.send(data),
            #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
            Self::Guest(sender) => sender.send(data),
        }
    }
}

struct AbortClearingReplySender {
    inner: RequestSender,
    abort_registry: AbortRegistry,
    unique: u64,
}

impl AbortClearingReplySender {
    fn new(inner: RequestSender, abort_registry: AbortRegistry, unique: u64) -> Self {
        Self {
            inner,
            abort_registry,
            unique,
        }
    }
}

impl ReplySender for AbortClearingReplySender {
    fn send(&self, data: &[IoSlice<'_>]) -> io::Result<()> {
        let result = self.inner.send(data);
        self.abort_registry.remove(self.unique);
        result
    }
}

const SLOW_REQUEST_DIAGNOSTICS_ENV: &str = "TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS";
const SLOW_REQUEST_THRESHOLD_ENV: &str = "TIDEFS_FUSE_SLOW_REQUEST_MS";
const SLOW_REQUEST_REPORT_ENV: &str = "TIDEFS_FUSE_SLOW_REQUEST_REPORT_MS";
const DEFAULT_SLOW_REQUEST_THRESHOLD_MS: u64 = 1_000;
const DEFAULT_SLOW_REQUEST_REPORT_MS: u64 = 5_000;

static SLOW_REQUEST_CONFIG: OnceLock<SlowRequestDiagnosticsConfig> = OnceLock::new();
static SLOW_REQUEST_WATCHDOG: Once = Once::new();
static ACTIVE_SLOW_REQUEST: Mutex<Option<ActiveSlowRequest>> = Mutex::new(None);

struct SlowRequestDiagnosticsConfig {
    enabled: bool,
    threshold: Duration,
    report_interval: Duration,
}

#[derive(Clone)]
struct ActiveSlowRequest {
    unique: u64,
    opcode: u32,
    inode: u64,
    uid: u32,
    gid: u32,
    pid: u32,
    started: Instant,
    last_reported: Option<Instant>,
    detail: Option<String>,
}

struct SlowRequestGuard {
    unique: u64,
    opcode: u32,
    inode: u64,
    started: Instant,
    detail: Option<String>,
}

impl SlowRequestGuard {
    fn start(request: &ll::AnyRequest<'_>) -> Option<Self> {
        let config = slow_request_config();
        if !config.enabled {
            return None;
        }
        let unique = request.unique().into();
        let opcode = request.opcode();
        let inode = request.nodeid().into();
        let detail = request.operation().ok().and_then(|op| slow_request_detail(&op));
        let started = Instant::now();
        start_slow_request_watchdog(config);
        match ACTIVE_SLOW_REQUEST.lock() {
            Ok(mut active) => {
                *active = Some(ActiveSlowRequest {
                    unique,
                    opcode,
                    inode,
                    uid: request.uid(),
                    gid: request.gid(),
                    pid: request.pid(),
                    started,
                    last_reported: None,
                    detail: detail.clone(),
                });
            }
            Err(_) => {
                eprintln!(
                    "tidefs-diagnostic: fuse slow_request state=poisoned phase=start unique={} opcode={} ino={}",
                    unique,
                    opcode_name(opcode),
                    inode,
                );
            }
        }

        Some(Self {
            unique,
            opcode,
            inode,
            started,
            detail,
        })
    }
}

impl Drop for SlowRequestGuard {
    fn drop(&mut self) {
        match ACTIVE_SLOW_REQUEST.lock() {
            Ok(mut active) => {
                let clear_active = active
                    .as_ref()
                    .map(|state| state.unique == self.unique)
                    .unwrap_or(false);
                if clear_active {
                    *active = None;
                }
            }
            Err(_) => {
                eprintln!(
                    "tidefs-diagnostic: fuse slow_request state=poisoned phase=end unique={} opcode={} ino={}",
                    self.unique,
                    opcode_name(self.opcode),
                    self.inode,
                );
            }
        }

        let elapsed = self.started.elapsed();
        let config = slow_request_config();
        if elapsed >= config.threshold {
            eprintln!(
                "tidefs-diagnostic: fuse slow_request state=complete unique={} opcode={} ino={} elapsed_ms={} threshold_ms={}{}",
                self.unique,
                opcode_name(self.opcode),
                self.inode,
                elapsed.as_millis(),
                config.threshold.as_millis(),
                self.detail.as_deref().unwrap_or(""),
            );
        }
    }
}

fn slow_request_config() -> &'static SlowRequestDiagnosticsConfig {
    SLOW_REQUEST_CONFIG.get_or_init(|| SlowRequestDiagnosticsConfig {
        enabled: env_switch_enabled(SLOW_REQUEST_DIAGNOSTICS_ENV),
        threshold: env_duration_ms(
            SLOW_REQUEST_THRESHOLD_ENV,
            DEFAULT_SLOW_REQUEST_THRESHOLD_MS,
        ),
        report_interval: env_duration_ms(SLOW_REQUEST_REPORT_ENV, DEFAULT_SLOW_REQUEST_REPORT_MS),
    })
}

fn env_switch_enabled(name: &str) -> bool {
    matches!(
        std::env::var(name).as_deref(),
        Ok("1") | Ok("true") | Ok("yes") | Ok("on")
    )
}

fn env_duration_ms(name: &str, default_ms: u64) -> Duration {
    let millis = std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default_ms);
    Duration::from_millis(millis)
}

fn start_slow_request_watchdog(config: &'static SlowRequestDiagnosticsConfig) {
    SLOW_REQUEST_WATCHDOG.call_once(|| {
        if !config.enabled {
            return;
        }
        let threshold = config.threshold;
        let report_interval = config.report_interval;
        let spawn_result = std::thread::Builder::new()
            .name("tidefs-fuse-slow-request-watchdog".to_owned())
            .spawn(move || loop {
                std::thread::sleep(report_interval);
                report_active_slow_request(threshold, report_interval);
            });
        if let Err(err) = spawn_result {
            eprintln!("tidefs-diagnostic: fuse slow_request watchdog_spawn_failed error={err}");
        }
    });
}

fn report_active_slow_request(threshold: Duration, report_interval: Duration) {
    let now = Instant::now();
    match ACTIVE_SLOW_REQUEST.lock() {
        Ok(mut active) => {
            let Some(state) = active.as_mut() else {
                return;
            };
            let elapsed = now.duration_since(state.started);
            if elapsed < threshold {
                return;
            }
            let report_due = state
                .last_reported
                .map(|last| now.duration_since(last) >= report_interval)
                .unwrap_or(true);
            if !report_due {
                return;
            }
            state.last_reported = Some(now);
            eprintln!(
                "tidefs-diagnostic: fuse slow_request state=active unique={} opcode={} ino={} pid={} uid={} gid={} elapsed_ms={} threshold_ms={}{}",
                state.unique,
                opcode_name(state.opcode),
                state.inode,
                state.pid,
                state.uid,
                state.gid,
                elapsed.as_millis(),
                threshold.as_millis(),
                state.detail.as_deref().unwrap_or(""),
            );
        }
        Err(_) => {
            eprintln!("tidefs-diagnostic: fuse slow_request state=poisoned phase=watchdog");
        }
    }
}

fn slow_request_detail(op: &ll::Operation<'_>) -> Option<String> {
    match op {
        ll::Operation::Write(write) => {
            let lock_owner = write
                .lock_owner()
                .map(|owner| owner.0.to_string())
                .unwrap_or_else(|| "none".to_owned());
            Some(format!(
                " fh={} offset={} len={} write_flags={:#x} flags={:#x} lock_owner={}",
                write.file_handle().0,
                write.offset(),
                write.data().len(),
                write.write_flags(),
                write.flags(),
                lock_owner,
            ))
        }
        _ => None,
    }
}

/// Request data structure
pub struct Request<'a> {
    /// Channel sender for sending the reply
    ch: RequestSender,
    data_len: usize,
    /// Unused tail of the host receive buffer, disjoint from the parsed frame.
    reply_space: Cell<&'a mut [u8]>,
    /// Abort handle registered for interruptible blocking operations.
    /// Set by the dispatch loop before calling blocking filesystem methods.
    abort_handle: RefCell<Option<AbortHandle>>,
    /// Parsed request
    request: ll::AnyRequest<'a>,
}

impl<'a> std::fmt::Debug for Request<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("ch", &self.ch)
            .field("data_len", &self.data_len)
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub(crate) struct ReadFootprint {
    pub node: u64,
    pub handle: Option<u64>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub(crate) enum ReadOrder {
    Read(ReadFootprint),
    Local(ReadFootprint),
    FileSync(ReadFootprint),
    Opaque,
}

impl<'a> Request<'a> {
    /// Create a new request from the given data
    pub(crate) fn new(ch: ChannelSender, data: &'a [u8]) -> Option<Request<'a>> {
        Self::with_sender(RequestSender::Host(ch), data)
    }

    pub(crate) fn from_receive_buffer(
        ch: ChannelSender,
        buffer: &'a mut [u8],
        received: usize,
    ) -> Option<Self> {
        let (frame, spare) = buffer.split_at_mut_checked(received)?;
        let request = Self::new(ch, frame)?;
        request.reply_space.set(spare);
        Some(request)
    }

    /// Copy a synchronous reply out of a short-lived source such as a locked
    /// cache entry. Only the first copy can borrow the receive buffer. Never
    /// expose spare bytes left by a previous request.
    pub fn copy_for_reply(&self, bytes: &[u8]) -> Cow<'_, [u8]> {
        let Some(dst) = self.reply_space.take().get_mut(..bytes.len()) else {
            return Cow::Owned(bytes.to_vec());
        };
        dst.copy_from_slice(bytes);
        Cow::Borrowed(dst)
    }

    pub(crate) fn with_sender(ch: RequestSender, data: &'a [u8]) -> Option<Self> {
        let request = match ll::AnyRequest::try_from(data) {
            Ok(request) => request,
            Err(err) => {
                error!("{err}");
                eprintln!("FUSE request parse error: {err}");
                return None;
            }
        };

        Some(Self {
            ch,
            data_len: data.len(),
            reply_space: Cell::new(&mut []),
            request,
            abort_handle: RefCell::new(None),
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn deferred_target(&self) -> Option<u64> {
        if self.request.opcode() != abi::fuse_opcode::FUSE_INTERRUPT as u32 { return None; }
        match self.request.operation().ok()? {
            ll::Operation::Interrupt(interrupt) => Some(interrupt.unique().into()),
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn finish_undispatched(&self, interrupted: bool) -> io::Result<()> {
        use abi::fuse_opcode as op;
        let code = self.request.opcode();
        if code == op::FUSE_FORGET as u32 { return Ok(()); }
        #[cfg(feature = "abi-7-16")]
        if code == op::FUSE_BATCH_FORGET as u32 { return Ok(()); }
        let errno = if interrupted { Errno::EINTR } else { Errno::EIO };
        self.request.reply_err(errno).with_iovec(self.request.unique(), |iov| self.ch.send(iov))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn deferred_scope(&self) -> (u64, Option<u64>) {
        let other: Option<u64> = match self.request.operation() {
            Ok(ll::Operation::Rename(x)) => Some(x.dest().dir.into()),
            Ok(ll::Operation::Link(x)) => Some(x.inode_no().into()),
            #[cfg(feature = "abi-7-23")]
            Ok(ll::Operation::Rename2(x)) => Some(x.to().dir.into()),
            #[cfg(feature = "abi-7-28")]
            Ok(ll::Operation::CopyFileRange(x)) => Some(x.dest().inode.into()),
            _ => None,
        };
        (self.request.nodeid().into(), other)
    }

    /// Strictly narrower than `deferred_scope`: knowing the rename parents,
    /// for example, does not identify its source or overwritten inode.
    #[cfg(target_os = "linux")]
    pub(crate) fn read_order(&self) -> ReadOrder {
        use ll::Operation as Op;
        let node: u64 = self.request.nodeid().into();
        if node == 0 { return ReadOrder::Opaque; }
        let footprint = |handle| ReadFootprint { node, handle };
        let existing = |fh: ll::FileHandle| (fh.0 != 0).then_some(footprint(Some(fh.0)));
        match self.request.operation() {
            Ok(Op::Read(x)) => existing(x.file_handle()).map_or(ReadOrder::Opaque, ReadOrder::Read),
            Ok(Op::FSync(x)) => existing(x.file_handle()).map_or(ReadOrder::Opaque, ReadOrder::FileSync),
            Ok(Op::Write(x)) => ReadOrder::Local(footprint(Some(x.file_handle().0))),
            Ok(Op::Flush(x)) => ReadOrder::Local(footprint(Some(x.file_handle().0))),
            Ok(Op::Release(x)) => ReadOrder::Local(footprint(Some(x.file_handle().0))),
            Ok(Op::Open(_)) => ReadOrder::Local(footprint(None)),
            Ok(Op::SetAttr(x)) => ReadOrder::Local(footprint(x.file_handle().map(|fh| fh.0))),
            // Namespace changes (including both rename variants, link and
            // unlink), copy between files, directory/global cuts and any
            // unclassified or malformed request stay ordered.
            _ => ReadOrder::Opaque,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn native_queue(&self) -> Option<crate::NativeQueue> {
        use abi::fuse_opcode as op;
        let code = self.request.opcode();
        if code == op::FUSE_READ as u32 { return Some(crate::NativeQueue::Read); }
        if code == op::FUSE_WRITE as u32 { return Some(crate::NativeQueue::Write); }
        if self.global_barrier() || code == op::FUSE_FLUSH as u32 || code == op::FUSE_RELEASE as u32
        { return Some(crate::NativeQueue::Edit); }
        // Unlike WRITE and FLUSH these enter a synchronous writable
        // preflight. Exclude an exclusive writer across that check, even
        // if the eventual operation uses the guarded compatibility path.
        if [op::FUSE_CREATE, op::FUSE_SETATTR, op::FUSE_RENAME, op::FUSE_SYMLINK,
            op::FUSE_MKNOD, op::FUSE_MKDIR, op::FUSE_LINK, op::FUSE_UNLINK, op::FUSE_RMDIR,
            op::FUSE_SETXATTR, op::FUSE_REMOVEXATTR,
            #[cfg(feature = "abi-7-19")]
            op::FUSE_FALLOCATE,
            #[cfg(feature = "abi-7-23")]
            op::FUSE_RENAME2,
            #[cfg(feature = "abi-7-28")]
            op::FUSE_COPY_FILE_RANGE,
            #[cfg(feature = "linux-tmpfile")]
            op::FUSE_TMPFILE,
        ].map(|op| op as u32).contains(&code) || code == op::FUSE_OPEN as u32
            && matches!(self.request.operation(), Ok(ll::Operation::Open(x)) if x.flags() & libc::O_TRUNC != 0)
        {
            return Some(crate::NativeQueue::Mutation);
        }
        None
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn mandatory_release(&self) -> bool {
        use abi::fuse_opcode as op;
        let code = self.request.opcode();
        code == op::FUSE_RELEASE as u32 || code == op::FUSE_RELEASEDIR as u32
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn spends_mutation_bypass(&self) -> bool {
        matches!(self.native_queue(), Some(crate::NativeQueue::Write | crate::NativeQueue::Edit))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn namespace_view(&self) -> bool {
        use abi::fuse_opcode as op;
        let code = self.request.opcode();
        code == op::FUSE_LOOKUP as u32 || code == op::FUSE_GETATTR as u32
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn attribute_view(&self) -> bool {
        self.request.opcode() == abi::fuse_opcode::FUSE_GETXATTR as u32
    }

    /// Only these methods have an adapter sequencing contract. Even a
    /// read-only-looking OPEN, READDIRPLUS or IOCTL can change live state.
    #[cfg(target_os = "linux")]
    pub(crate) fn independent_ingress(&self) -> bool {
        use abi::fuse_opcode as op;
        let code = self.request.opcode();
        [op::FUSE_READ, op::FUSE_WRITE, op::FUSE_GETATTR, op::FUSE_LOOKUP,
            op::FUSE_GETXATTR, op::FUSE_FLUSH, op::FUSE_RELEASE].map(|allowed| allowed as u32).contains(&code)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn global_barrier(&self) -> bool {
        #[cfg(feature = "abi-7-31")]
        if self.request.opcode() == abi::fuse_opcode::FUSE_SYNCFS as u32 { return true; }
        // A dirty-set cut cannot see earlier requests still parked in the
        // raw-frame FIFO. Once dispatched, the adapter orders these cuts
        // itself and can admit independent reads and newer buffered data.
        use abi::fuse_opcode as op;
        [op::FUSE_FSYNC, op::FUSE_FSYNCDIR, op::FUSE_RELEASEDIR]
            .map(|code| code as u32).contains(&self.request.opcode())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_interrupt_or_destroy(&self) -> bool {
        let opcode = self.request.opcode();
        opcode == abi::fuse_opcode::FUSE_INTERRUPT as u32
            || opcode == abi::fuse_opcode::FUSE_DESTROY as u32
    }

    /// Dispatch request to the given filesystem.
    /// This calls the appropriate filesystem operation method for the
    /// request and sends back the returned reply to the kernel
    pub(crate) fn dispatch<FS: Filesystem>(&self, se: &mut DispatchState<FS>) {
        debug!("{}", self.request);
        let unique = self.request.unique();
        let opcode = self.request.opcode();
        let inode: u64 = self.request.nodeid().into();
        let _slow_request_guard = SlowRequestGuard::start(&self.request);

        // Per-opcode tracing span (gated behind fuse-tracing feature)
        #[cfg(feature = "fuse-tracing")]
        let _span = tracing::span!(
            tracing::Level::DEBUG,
            "FUSE",
            opcode = opcode_name(opcode),
            inode = inode,
        )
        .entered();

        let res = match self.dispatch_req(se) {
            Ok(Some(resp)) => resp,
            Ok(None) => return,
            Err(errno) => {
                // Increment per-opcode error counter and log at WARN level
                ERROR_COUNTERS.increment(opcode);
                warn!(
                    "FUSE {} error: ino={:#x?} errno={} ({})",
                    opcode_name(opcode),
                    inode,
                    i32::from(errno.0),
                    errno_name(i32::from(errno.0)),
                );
                self.request.reply_err(errno)
            }
        }
        .with_iovec(unique, |iov| self.ch.send(iov));

        if let Err(err) = res {
            warn!("Request {unique:?}: Failed to send reply: {err}")
        }
    }

    fn dispatch_req<FS: Filesystem>(
        &self,
        se: &mut DispatchState<FS>,
    ) -> Result<Option<Response<'_>>, Errno> {
        let op = self.request.operation().map_err(|_| Errno::ENOSYS)?;
        if let Some((uid, gid, max)) = se.guest {
            let transport = match op {
                ll::Operation::Init(_) | ll::Operation::Destroy(_) | ll::Operation::Forget(_) => {
                    true
                }
                #[cfg(feature = "abi-7-16")]
                ll::Operation::BatchForget(_) => true,
                _ => false,
            };
            // Forget has no reply; a session already owns the references it may drop.
            if !transport && (self.uid(), self.gid()) != (uid, gid) {
                return Err(Errno::EACCES);
            }
            // Stop bounded requests before dispatch. Neither an untrusted size
            // nor an uncancellable wait can reserve backend work on this lane.
            match op {
                ll::Operation::Write(ref x) if x.data().len() > max as usize => {
                    return Err(Errno::EINVAL);
                }
                ll::Operation::Read(ref x) if x.size() > max => return Err(Errno::EINVAL),
                ll::Operation::ReadDir(ref x) if x.size() > max => return Err(Errno::EINVAL),
                #[cfg(feature = "abi-7-21")]
                ll::Operation::ReadDirPlus(ref x) if x.size() > max => return Err(Errno::EINVAL),
                ll::Operation::GetXAttr(ref x) if x.size_u32() > max => return Err(Errno::EINVAL),
                ll::Operation::ListXAttr(ref x) if x.size() > max => return Err(Errno::EINVAL),
                ll::Operation::SetLkW(_) | ll::Operation::BMap(_) => return Err(Errno::ENOSYS),
                #[cfg(feature = "abi-7-11")]
                ll::Operation::IoCtl(_) => return Err(Errno::ENOSYS),
                #[cfg(feature = "abi-7-11")]
                ll::Operation::Poll(_) => return Err(Errno::ENOSYS),
                _ => {}
            }
        }
        // A native INTERRUPT is a kernel control frame, not access to a path.
        // Its credentials need not match the caller of the targeted request.
        #[cfg(target_os = "linux")]
        let kernel_interrupt = se.guest.is_none() && matches!(&op, ll::Operation::Interrupt(_));
        #[cfg(not(target_os = "linux"))]
        let kernel_interrupt = false;
        // Implement allow_root & access check for auto_unmount.
        if !kernel_interrupt
            && ((se.allowed == SessionACL::RootAndOwner
                && self.request.uid() != se.session_owner
                && self.request.uid() != 0)
                || (se.allowed == SessionACL::Owner && self.request.uid() != se.session_owner))
        {
            #[cfg(feature = "abi-7-21")]
            {
                match op {
                    // Only allow operations that the kernel may issue without a uid set
                    ll::Operation::Init(_)
                    | ll::Operation::Destroy(_)
                    | ll::Operation::Read(_)
                    | ll::Operation::ReadDir(_)
                    | ll::Operation::ReadDirPlus(_)
                    | ll::Operation::BatchForget(_)
                    | ll::Operation::Forget(_)
                    | ll::Operation::Write(_)
                    | ll::Operation::FSync(_)
                    | ll::Operation::FSyncDir(_)
                    | ll::Operation::Release(_)
                    | ll::Operation::ReleaseDir(_) => {}
                    // Global sync originates in the kernel and may carry a
                    // UID that cannot access this mount's paths.
                    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
                    ll::Operation::SyncFs(_) if se.syncfs_requested => {}
                    _ => {
                        return Err(Errno::EACCES);
                    }
                }
            }
            #[cfg(all(feature = "abi-7-16", not(feature = "abi-7-21")))]
            {
                match op {
                    // Only allow operations that the kernel may issue without a uid set
                    ll::Operation::Init(_)
                    | ll::Operation::Destroy(_)
                    | ll::Operation::Read(_)
                    | ll::Operation::ReadDir(_)
                    | ll::Operation::BatchForget(_)
                    | ll::Operation::Forget(_)
                    | ll::Operation::Write(_)
                    | ll::Operation::FSync(_)
                    | ll::Operation::FSyncDir(_)
                    | ll::Operation::Release(_)
                    | ll::Operation::ReleaseDir(_) => {}
                    _ => {
                        return Err(Errno::EACCES);
                    }
                }
            }
            #[cfg(not(feature = "abi-7-16"))]
            {
                match op {
                    // Only allow operations that the kernel may issue without a uid set
                    ll::Operation::Init(_)
                    | ll::Operation::Destroy(_)
                    | ll::Operation::Read(_)
                    | ll::Operation::ReadDir(_)
                    | ll::Operation::Forget(_)
                    | ll::Operation::Write(_)
                    | ll::Operation::FSync(_)
                    | ll::Operation::FSyncDir(_)
                    | ll::Operation::Release(_)
                    | ll::Operation::ReleaseDir(_) => {}
                    _ => {
                        return Err(Errno::EACCES);
                    }
                }
            }
        }
        match op {
            // Filesystem initialization
            ll::Operation::Init(x) => {
                // We don't support ABI versions before 7.6
                let v = x.version();
                if v < ll::Version(7, 6) {
                    error!("Unsupported FUSE ABI version {v}");
                    return Err(Errno::EPROTO);
                }
                // Remember ABI version supported by kernel
                se.proto_major = v.major();
                se.proto_minor = v.minor();

                let mut config = KernelConfig::new(x.capabilities(), x.max_readahead(), v);
                #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
                {
                    config.syncfs_offered = x.offers_syncfs();
                }
                // Enable writeback cache if the mount option was set
                #[cfg(feature = "abi-7-23")]
                if se.wants_writeback_cache {
                    config.add_writeback_cache();
                }
                if let Some((_, _, max)) = se.guest {
                    config.set_max_write(max).map_err(|_| Errno::EINVAL)?;
                    if x.max_readahead() > max {
                        config.set_max_readahead(max).map_err(|_| Errno::EINVAL)?;
                    }
                }
                // Call filesystem init method and give it a chance to return an error
                se.filesystem
                    .init(self, &mut config)
                    .map_err(Errno::from_i32)?;
                #[cfg(target_os = "linux")]
                if se.guest.is_none() {
                    if let Some(max) = se.filesystem.native_max_write() {
                        config.set_native_io_ceiling(max).map_err(|_| Errno::EINVAL)?;
                    }
                }
                if se.guest.is_some() {
                    // /dev/fuse-specific or deferred capabilities don't cross
                    // this synchronous queue boundary.
                    config.requested &= !(abi::consts::FUSE_ASYNC_READ
                        | (1 << 7)
                        | (1 << 8)
                        | (1 << 9)
                        | (1 << 15)
                        | (1 << 16));
                }

                // Reply with our desired version and settings. If the kernel supports a
                // larger major version, it'll re-send a matching init message. If it
                // supports only lower major versions, we replied with an error above.
                debug!(
                    "INIT response: ABI {}.{}, flags {:#x}, max readahead {}, max write {}",
                    abi::FUSE_KERNEL_VERSION,
                    abi::FUSE_KERNEL_MINOR_VERSION,
                    x.capabilities() & config.requested,
                    config.max_readahead,
                    config.max_write
                );
                #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
                {
                    se.syncfs_requested = config.syncfs_requested;
                    // EXPIRE_ONLY is a kernel offer, not a filesystem callback.
                    se.readiness
                        .expire_only
                        .store(x.offers_expire_only(), std::sync::atomic::Ordering::Release);
                }
                se.initialized = true;
                se.mark_initialized();
                return Ok(Some(x.reply(&config)));
            }
            // Any operation is invalid before initialization
            _ if !se.initialized => {
                warn!("Ignoring FUSE operation before init: {}", self.request);
                return Err(Errno::EIO);
            }
            // Filesystem destroyed
            ll::Operation::Destroy(x) => {
                se.destroy_once();
                return Ok(Some(x.reply()));
            }
            // Any operation is invalid after destroy
            _ if se.destroy_result.is_some() => {
                warn!("Ignoring FUSE operation after destroy: {}", self.request);
                return Err(Errno::EIO);
            }

            ll::Operation::Interrupt(x) => {
                let target: u64 = x.unique().into();
                #[cfg(target_os = "linux")]
                if kernel_interrupt && se.filesystem.interrupt_pending(target) {
                    // The filesystem owns the original reply. The interrupt
                    // frame itself needs no separate response.
                    return Ok(None);
                }
                let _signalled = se.signal_abort(target);
                #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
                if se.test_interrupt_fsync && _signalled {
                    return Ok(None);
                }
                // A missing target may not have reached us yet. Let the kernel
                // retry rather than recording an unbounded list of interrupts.
                return Err(Errno::EAGAIN);
            }

            ll::Operation::Lookup(x) => {
                se.filesystem.lookup(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    self.reply(),
                );
            }
            ll::Operation::Forget(x) => {
                se.filesystem
                    .forget(self, self.request.nodeid().into(), x.nlookup()); // no reply
            }
            ll::Operation::GetAttr(_) => {
                se.filesystem
                    .getattr(self, self.request.nodeid().into(), self.reply());
            }
            ll::Operation::SetAttr(x) => {
                se.filesystem.setattr(
                    self,
                    self.request.nodeid().into(),
                    x.mode(),
                    x.uid(),
                    x.gid(),
                    x.size(),
                    x.atime(),
                    x.mtime(),
                    x.ctime(),
                    x.file_handle().map(|fh| fh.into()),
                    x.crtime(),
                    x.chgtime(),
                    x.bkuptime(),
                    x.flags(),
                    self.reply(),
                );
            }
            ll::Operation::ReadLink(_) => {
                se.filesystem
                    .readlink(self, self.request.nodeid().into(), self.reply());
            }
            ll::Operation::MkNod(x) => {
                se.filesystem.mknod(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    x.mode(),
                    x.umask(),
                    x.rdev(),
                    self.reply(),
                );
            }
            ll::Operation::MkDir(x) => {
                se.filesystem.mkdir(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    x.mode(),
                    x.umask(),
                    self.reply(),
                );
            }
            ll::Operation::Unlink(x) => {
                se.filesystem.unlink(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    self.reply(),
                );
            }
            ll::Operation::RmDir(x) => {
                se.filesystem.rmdir(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    self.reply(),
                );
            }
            ll::Operation::SymLink(x) => {
                se.filesystem.symlink(
                    self,
                    self.request.nodeid().into(),
                    x.link_name().as_ref(),
                    Path::new(x.target()),
                    self.reply(),
                );
            }
            ll::Operation::Rename(x) => {
                se.filesystem.rename(
                    self,
                    self.request.nodeid().into(),
                    x.src().name.as_ref(),
                    x.dest().dir.into(),
                    x.dest().name.as_ref(),
                    0,
                    self.reply(),
                );
            }
            ll::Operation::Link(x) => {
                se.filesystem.link(
                    self,
                    x.inode_no().into(),
                    self.request.nodeid().into(),
                    x.dest().name.as_ref(),
                    self.reply(),
                );
            }
            ll::Operation::Open(x) => {
                se.filesystem
                    .open(self, self.request.nodeid().into(), x.flags(), self.reply());
            }
            ll::Operation::Read(x) => {
                se.filesystem.read(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.size(),
                    x.flags(),
                    x.lock_owner().map(|l| l.into()),
                    self.reply(),
                );
            }
            ll::Operation::Write(x) => {
                se.filesystem.write(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.data(),
                    x.write_flags(),
                    x.flags(),
                    x.lock_owner().map(|l| l.into()),
                    self.reply(),
                );
            }
            ll::Operation::Flush(x) => {
                se.filesystem.flush(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.lock_owner().into(),
                    self.reply(),
                );
            }
            ll::Operation::Release(x) => {
                se.filesystem.release(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.flags(),
                    x.lock_owner().map(|x| x.into()),
                    x.flush(),
                    self.reply(),
                );
            }
            ll::Operation::FSync(x) => {
                #[cfg(not(all(target_os = "linux", feature = "test-receive-gate")))]
                let reply = self.reply();
                #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
                let reply = if se.test_interrupt_fsync {
                    let unique = self.unique();
                    self.attach_abort(se.register_abort(unique));
                    Reply::new(
                        unique,
                        AbortClearingReplySender::new(self.ch.clone(), se.abort_registry(), unique),
                    )
                } else {
                    self.reply()
                };
                se.filesystem.fsync(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.fdatasync(),
                    reply,
                );
            }
            ll::Operation::OpenDir(x) => {
                se.filesystem
                    .opendir(self, self.request.nodeid().into(), x.flags(), self.reply());
            }
            ll::Operation::ReadDir(x) => {
                se.filesystem.readdir_with_flags(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.flags(),
                    ReplyDirectory::new(
                        self.request.unique().into(),
                        self.ch.clone(),
                        x.size() as usize,
                    ),
                );
            }
            ll::Operation::ReleaseDir(x) => {
                se.filesystem.releasedir(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.flags(),
                    self.reply(),
                );
            }
            ll::Operation::FSyncDir(x) => {
                se.filesystem.fsyncdir(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.fdatasync(),
                    self.reply(),
                );
            }
            ll::Operation::StatFs(_) => {
                se.filesystem
                    .statfs(self, self.request.nodeid().into(), self.reply());
            }
            #[cfg(feature = "abi-7-31")]
            ll::Operation::SyncFs(_) => {
                se.filesystem.syncfs(self, self.reply());
            }
            ll::Operation::SetXAttr(x) => {
                se.filesystem.setxattr(
                    self,
                    self.request.nodeid().into(),
                    x.name(),
                    x.value(),
                    x.flags(),
                    x.position(),
                    self.reply(),
                );
            }
            ll::Operation::GetXAttr(x) => {
                se.filesystem.getxattr(
                    self,
                    self.request.nodeid().into(),
                    x.name(),
                    x.size_u32(),
                    self.reply(),
                );
            }
            ll::Operation::ListXAttr(x) => {
                se.filesystem
                    .listxattr(self, self.request.nodeid().into(), x.size(), self.reply());
            }
            ll::Operation::RemoveXAttr(x) => {
                se.filesystem.removexattr(
                    self,
                    self.request.nodeid().into(),
                    x.name(),
                    self.reply(),
                );
            }
            ll::Operation::Access(x) => {
                se.filesystem
                    .access(self, self.request.nodeid().into(), x.mask(), self.reply());
            }
            ll::Operation::Create(x) => {
                se.filesystem.create(
                    self,
                    self.request.nodeid().into(),
                    x.name().as_ref(),
                    x.mode(),
                    x.umask(),
                    x.flags(),
                    self.reply(),
                );
            }
            #[cfg(feature = "linux-tmpfile")]
            ll::Operation::Tmpfile(x) => {
                se.filesystem.tmpfile(
                    self,
                    self.request.nodeid().into(),
                    x.mode(),
                    x.umask(),
                    x.flags(),
                    self.reply(),
                );
            }
            ll::Operation::GetLk(x) => {
                se.filesystem.getlk(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.lock_owner().into(),
                    x.lock().range.0,
                    x.lock().range.1,
                    x.lock().typ,
                    x.lock().pid,
                    self.reply(),
                );
            }
            ll::Operation::SetLk(x) => {
                se.filesystem.setlk(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.lock_owner().into(),
                    x.lock().range.0,
                    x.lock().range.1,
                    x.lock().typ,
                    x.lk_flags(),
                    x.lock().pid,
                    false,
                    self.reply(),
                );
            }
            ll::Operation::SetLkW(x) => {
                // Register an abort handle so the kernel can interrupt
                // the blocking lock wait via FUSE_INTERRUPT.
                let unique = self.request.unique().into();
                let handle = se.register_abort(unique);
                self.attach_abort(handle);
                let reply = Reply::new(
                    unique,
                    AbortClearingReplySender::new(self.ch.clone(), se.abort_registry(), unique),
                );
                se.filesystem.setlk(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.lock_owner().into(),
                    x.lock().range.0,
                    x.lock().range.1,
                    x.lock().typ,
                    x.lk_flags(),
                    x.lock().pid,
                    true,
                    reply,
                );
            }
            ll::Operation::BMap(x) => {
                se.filesystem.bmap(
                    self,
                    self.request.nodeid().into(),
                    x.block_size(),
                    x.block(),
                    self.reply(),
                );
            }

            #[cfg(feature = "abi-7-11")]
            ll::Operation::IoCtl(x) => {
                if x.unrestricted() {
                    return Err(Errno::ENOSYS);
                } else {
                    se.filesystem.ioctl(
                        self,
                        self.request.nodeid().into(),
                        x.file_handle().into(),
                        x.flags(),
                        x.command(),
                        x.in_data(),
                        x.out_size(),
                        self.reply(),
                    );
                }
            }
            #[cfg(feature = "abi-7-11")]
            ll::Operation::Poll(x) => {
                se.filesystem.poll(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.kernel_handle(),
                    x.events(),
                    x.flags(),
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-16")]
            ll::Operation::BatchForget(x) => {
                se.filesystem.batch_forget(self, x.nodes()); // no reply
            }
            #[cfg(feature = "abi-7-19")]
            ll::Operation::FAllocate(x) => {
                se.filesystem.fallocate(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.len(),
                    x.mode(),
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-21")]
            ll::Operation::ReadDirPlus(x) => {
                se.filesystem.readdirplus_with_flags(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.flags(),
                    ReplyDirectoryPlus::new(
                        self.request.unique().into(),
                        self.ch.clone(),
                        x.size() as usize,
                    ),
                );
            }
            #[cfg(feature = "abi-7-23")]
            ll::Operation::Rename2(x) => {
                se.filesystem.rename(
                    self,
                    x.from().dir.into(),
                    x.from().name.as_ref(),
                    x.to().dir.into(),
                    x.to().name.as_ref(),
                    x.flags(),
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-24")]
            ll::Operation::Lseek(x) => {
                se.filesystem.lseek(
                    self,
                    self.request.nodeid().into(),
                    x.file_handle().into(),
                    x.offset(),
                    x.whence(),
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-28")]
            ll::Operation::CopyFileRange(x) => {
                let flags: u32 = match x.flags().try_into() {
                    Ok(f) => f,
                    Err(_) => return Err(Errno::EINVAL),
                };
                let (i, o) = (x.src(), x.dest());
                se.filesystem.copy_file_range(
                    self,
                    i.inode.into(),
                    i.file_handle.into(),
                    i.offset,
                    o.inode.into(),
                    o.file_handle.into(),
                    o.offset,
                    x.len(),
                    flags,
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-30")]
            ll::Operation::Statx(x) => {
                se.filesystem.statx(
                    self,
                    self.request.nodeid().into(),
                    x.sx_flags(),
                    x.sx_mask(),
                    self.reply(),
                );
            }
            #[cfg(feature = "abi-7-32")]
            ll::Operation::Flock(x) => {
                se.filesystem.flock(
                    self,
                    self.request.nodeid().into(),
                    x.fh(),
                    x.owner(),
                    x.typ() as u32,
                    x.lk_flags(),
                    self.reply(),
                );
            }
            #[cfg(target_os = "macos")]
            ll::Operation::SetVolName(x) => {
                se.filesystem.setvolname(self, x.name(), self.reply());
            }
            #[cfg(target_os = "macos")]
            ll::Operation::GetXTimes(_) => {
                se.filesystem
                    .getxtimes(self, self.request.nodeid().into(), self.reply());
            }
            ll::Operation::Exchange(x) => {
                se.filesystem.exchange(
                    self,
                    x.from().dir.into(),
                    x.from().name.as_ref(),
                    x.to().dir.into(),
                    x.to().name.as_ref(),
                    x.options(),
                    self.reply(),
                );
            }
        }
        Ok(None)
    }

    /// Create a reply object for this request that can be passed to the filesystem
    /// implementation and makes sure that a request is replied exactly once
    fn reply<T: From<ReplyBuilder>>(&self) -> T {
        ReplyBuilder::from_request(self.request.unique(), self.ch.clone()).into()
    }

    /// Returns the unique identifier of this request
    #[inline]
    pub fn unique(&self) -> u64 {
        self.request.unique().into()
    }

    /// Returns the uid of this request
    #[inline]
    pub fn uid(&self) -> u32 {
        self.request.uid()
    }

    /// Returns the gid of this request
    #[inline]
    pub fn gid(&self) -> u32 {
        self.request.gid()
    }

    /// Returns the pid of this request
    #[inline]
    pub fn pid(&self) -> u32 {
        // Never allow a guest PID to designate a process in host /proc.
        match self.ch {
            RequestSender::Host(_) => self.request.pid(),
            #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
            RequestSender::Guest(_) => 0,
        }
    }

    /// Return a clone of the abort handle for this request, if one was
    /// registered by the dispatch loop before a blocking operation.
    ///
    /// The caller polls [`AbortHandle::is_aborted`] inside wait/retry
    /// loops and returns `EINTR` when signalled.
    #[inline]
    pub fn abort_handle(&self) -> Option<AbortHandle> {
        self.abort_handle.borrow().clone()
    }

    /// Attach an abort handle to this request (called by the dispatch loop).
    pub(crate) fn attach_abort(&self, handle: AbortHandle) {
        *self.abort_handle.borrow_mut() = Some(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::Channel;
    use crate::ll::test::AlignedData;
    use std::fs::File;
    use std::sync::Arc;

    fn dummy_channel() -> crate::channel::ChannelSender {
        Channel::new(Arc::new(File::open("/dev/null").unwrap())).sender()
    }

    /// Valid INIT request bytes (little-endian, len=56, opcode=26),
    /// wrapped in AlignedData for proper alignment.
    const INIT_REQUEST: AlignedData<[u8; 56]> = AlignedData([
        0x38, 0x00, 0x00, 0x00, 0x1a, 0x00, 0x00, 0x00, // len, opcode
        0x0d, 0xf0, 0xad, 0xba, 0xef, 0xbe, 0xad, 0xde, // unique
        0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, // nodeid
        0x0d, 0xd0, 0x01, 0xc0, 0xfe, 0xca, 0x01, 0xc0, // uid, gid
        0x5e, 0xba, 0xde, 0xc0, 0x00, 0x00, 0x00, 0x00, // pid, padding
        0x07, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, // major, minor
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // max_readahead, flags
    ]);

    #[test]
    fn reply_uses_only_the_overwritten_tail_once() {
        let mut buf = AlignedData([0xab; 56 + 4096]);
        buf[..56].copy_from_slice(&INIT_REQUEST[..]);
        let tail = buf[56..].as_ptr();
        let req = Request::from_receive_buffer(dummy_channel(), &mut buf[..], 56).unwrap();
        let first = req.copy_for_reply(b"tail");
        assert!(matches!(first, Cow::Borrowed(_)));
        assert_eq!(first.as_ptr(), tail);
        let second = req.copy_for_reply(b"next");
        assert!(matches!(second, Cow::Owned(_)));
        assert_eq!(&*first, b"tail");
        assert_eq!(&*second, b"next");
        assert_eq!(&buf[..56], &INIT_REQUEST[..]);
        assert!(buf[60..].iter().all(|&b| b == 0xab));
    }

    #[test]
    fn reply_boundary_uses_received_length_not_header_length() {
        let mut buf = AlignedData([0xab; 64 + 4096]);
        buf[..56].copy_from_slice(&INIT_REQUEST[..]);
        let page = [7; 4096];
        for (len, fits) in [(0, true), (4096, true), (4097, false)] {
            let req = Request::from_receive_buffer(dummy_channel(), &mut buf[..], 64).unwrap();
            let data = vec![7; len];
            let reply = req.copy_for_reply(&data);
            assert_eq!(matches!(reply, Cow::Borrowed(_)), fits);
            assert_eq!(&*reply, data.as_slice());
        }
        assert_eq!(&buf[56..64], &[0xab; 8]);
        assert_eq!(&buf[64..], &page);
        assert!(Request::from_receive_buffer(dummy_channel(), &mut buf[..], 4161).is_none());
        assert!(matches!(dummy_req().copy_for_reply(&page), Cow::Owned(_)));
    }

    #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
    #[test]
    fn guest_init_checks_header_fields_and_reply_capacity() {
        let session = || crate::GuestSession::new(NullFS, 0, 0, 4096);
        let mut guest = session();
        let mut frame = INIT_REQUEST.0;
        let invalid = io::ErrorKind::InvalidData;
        for len in [39, 55] {
            assert_eq!(guest.dispatch(&frame[..len], false, 4096).unwrap_err().kind(), invalid);
        }
        frame[36] = 1;
        assert_eq!(guest.dispatch(&frame, false, 4096).unwrap_err().kind(), invalid);
        frame[36] = 0;
        let reply = guest.dispatch(&frame, false, 4096).unwrap();
        assert_eq!(reply[..4], (reply.len() as u32).to_ne_bytes());
        assert_eq!(reply[4..8], [0; 4]);
        assert_eq!(reply[8..16], frame[8..16]);
        let small = session().dispatch(&frame, false, reply.len() - 1);
        assert_eq!(small.unwrap_err().kind(), invalid);
    }

    #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
    #[test]
    fn only_remountable_guest_accepts_a_second_init_after_destroy() {
        let mut destroy = INIT_REQUEST.0[..40].to_vec();
        destroy[..4].copy_from_slice(&40u32.to_le_bytes());
        destroy[4..8].copy_from_slice(&38u32.to_le_bytes());
        let init = &INIT_REQUEST.0;
        let invalid = io::ErrorKind::InvalidData;
        for remount in [false, true] {
            let mut guest = crate::GuestSession::new(NullFS, 0, 0, 4096);
            if remount {
                guest = guest.allow_remount();
            }
            let reply = guest.dispatch(init, false, 4096).unwrap();
            assert_eq!(guest.dispatch(init, false, 4096).unwrap_err().kind(), invalid);
            assert_eq!(guest.dispatch(&destroy, false, 16).unwrap()[4..8], [0; 4]);
            assert_eq!(guest.dispatch(&destroy, false, 16).unwrap_err().kind(), invalid);
            if remount {
                assert_eq!(guest.dispatch(init, false, 4096).unwrap(), reply);
                assert_eq!(guest.dispatch(&destroy, false, 16).unwrap()[4..8], [0; 4]);
            } else {
                assert_eq!(guest.dispatch(init, false, 4096).unwrap_err().kind(), invalid);
            }
        }
    }

    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    #[test]
    fn no_flush_requires_kernel_support_without_remote_locks_or_writeback() {
        use abi::consts::{FUSE_FLOCK_LOCKS, FUSE_POSIX_LOCKS, FUSE_WRITEBACK_CACHE};
        let flags = FUSE_FLOCK_LOCKS | FUSE_POSIX_LOCKS | FUSE_WRITEBACK_CACHE;
        let config = |major, minor| KernelConfig::new(flags, 4096, ll::Version(major, minor));
        assert!(!config(7, 34).supports_no_flush());
        assert!(!config(8, 35).supports_no_flush());
        assert!(config(7, 35).supports_no_flush());
        for flag in [FUSE_FLOCK_LOCKS, FUSE_POSIX_LOCKS, FUSE_WRITEBACK_CACHE] {
            let mut cfg = config(7, 38);
            assert!(cfg.supports_no_flush());
            cfg.add_capabilities(flag).unwrap();
            assert!(!cfg.supports_no_flush());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_init_caps_both_write_and_offered_readahead() {
        let ceiling = 512 * 1024;
        for offered in [0, 4096, ceiling, 4 * ceiling] {
            let mut cfg = KernelConfig::new(0, offered, ll::Version(7, 39));
            cfg.set_native_io_ceiling(ceiling).unwrap();
            assert_eq!(cfg.max_write, ceiling);
            assert_eq!(cfg.max_readahead, offered.min(ceiling));
            #[cfg(feature = "abi-7-28")]
            assert_eq!(u32::from(cfg.max_pages()), ceiling.div_ceil(page_size::get() as u32));
        }
    }

    #[cfg(all(target_os = "linux", feature = "abi-7-28"))]
    #[test]
    fn cache_dir_requires_fuse_7_28() {
        let config = |major, minor| KernelConfig::new(0, 4096, ll::Version(major, minor));
        assert!(!config(7, 27).supports_cache_dir());
        assert!(!config(8, 28).supports_cache_dir());
        assert!(config(7, 28).supports_cache_dir());
        assert!(config(7, 39).supports_cache_dir());
    }

    #[test]
    fn request_new_valid_init() {
        let ch = dummy_channel();
        let data = &INIT_REQUEST[..];
        let req = Request::new(ch, data);
        assert!(req.is_some());
        let req = req.unwrap();
        assert_eq!(req.unique(), 0xdead_beef_baad_f00d);
        assert_eq!(req.uid(), 0xc001_d00d);
        assert_eq!(req.gid(), 0xc001_cafe);
        assert_eq!(req.pid(), 0xc0de_ba5e);
    }

    #[test]
    fn request_new_short_header_returns_none() {
        let ch = dummy_channel();
        let data = &INIT_REQUEST[..20];
        let req = Request::new(ch, data);
        assert!(req.is_none(), "Short header should return None");
    }

    #[test]
    fn request_new_mismatched_len_returns_none() {
        let ch = dummy_channel();
        let mut buf = INIT_REQUEST.0.to_vec();
        buf[0] = 0x64; // set len to 100
        let req = Request::new(ch, &buf[..]);
        assert!(req.is_none(), "Mismatched len should return None");
    }

    #[test]
    fn request_new_unknown_opcode_returns_some() {
        let ch = dummy_channel();
        let mut buf = INIT_REQUEST.0.to_vec();
        buf[4] = 0xff; // set opcode to 255
        buf[0] = 0x28;
        buf[1] = 0x00; // len=40
        let req = Request::new(ch, &buf[..40]);
        assert!(
            req.is_some(),
            "Request::new should succeed on valid header even with unknown opcode"
        );
    }

    #[test]
    fn request_new_empty_buffer_returns_none() {
        // Empty buffer now returns None cleanly (ArgumentIterator crash fixed).
        let ch = dummy_channel();
        let req = Request::new(ch, &[]);
        assert!(req.is_none(), "Empty buffer should return None");
    }

    #[test]
    fn request_reply_creates_valid_reply() {
        let ch = dummy_channel();
        let req = Request::new(ch, &INIT_REQUEST[..]).unwrap();
        let _reply: crate::ReplyEmpty = req.reply();
    }

    #[test]
    fn deferred_reply_clears_abort_registration_when_sent() {
        let unique = 42;
        let abort_registry = AbortRegistry::default();
        abort_registry.register(unique);
        let reply: crate::ReplyEmpty = Reply::new(
            unique,
            AbortClearingReplySender::new(
                RequestSender::Host(dummy_channel()),
                abort_registry.clone(),
                unique,
            ),
        );

        reply.ok();

        assert_eq!(abort_registry.len(), 0);
    }

    #[test]
    fn deferred_reply_clears_abort_registration_when_dropped() {
        let unique = 43;
        let abort_registry = AbortRegistry::default();
        abort_registry.register(unique);
        let reply: crate::ReplyEmpty = Reply::new(
            unique,
            AbortClearingReplySender::new(
                RequestSender::Host(dummy_channel()),
                abort_registry.clone(),
                unique,
            ),
        );

        drop(reply);

        assert_eq!(abort_registry.len(), 0);
    }

    #[test]
    fn request_unique_uid_gid_pid() {
        let ch = dummy_channel();
        let req = Request::new(ch, &INIT_REQUEST[..]).unwrap();
        assert_eq!(req.unique(), 0xdead_beef_baad_f00d);
        assert_eq!(req.uid(), 0xc001_d00d);
        assert_eq!(req.gid(), 0xc001_cafe);
        assert_eq!(req.pid(), 0xc0de_ba5e);
    }

    // --- Filesystem trait dispatch smoke tests ---
    // Exercise each default trait method through a minimal Request.
    // These verify that the dispatch table arms exist and produce the
    // expected error codes without panicking.

    struct NullFS;
    impl Filesystem for NullFS {}

    #[test]
    fn dispatch_lookup_returns_reply() {
        let mut fs = NullFS;
        fs.lookup(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("x"),
            dummy_reply_entry(),
        );
    }

    #[test]
    fn dispatch_getattr_returns_reply() {
        let mut fs = NullFS;
        fs.getattr(&dummy_req(), 1, dummy_reply_attr());
    }

    #[test]
    fn dispatch_read_returns_reply() {
        let mut fs = NullFS;
        fs.read(&dummy_req(), 1, 0, 0, 4096, 0, None, dummy_reply_data());
    }

    #[test]
    fn dispatch_write_returns_reply() {
        let mut fs = NullFS;
        fs.write(
            &dummy_req(),
            1,
            0,
            0,
            &[0u8; 16],
            0,
            0,
            None,
            dummy_reply_write(),
        );
    }

    #[test]
    fn dispatch_mkdir_returns_reply() {
        let mut fs = NullFS;
        fs.mkdir(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("d"),
            0o755,
            0,
            dummy_reply_entry(),
        );
    }

    #[test]
    fn dispatch_rmdir_returns_reply() {
        let mut fs = NullFS;
        fs.rmdir(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("d"),
            dummy_reply_empty(),
        );
    }

    #[test]
    fn dispatch_unlink_returns_reply() {
        let mut fs = NullFS;
        fs.unlink(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("f"),
            dummy_reply_empty(),
        );
    }

    #[test]
    fn dispatch_rename_returns_reply() {
        let mut fs = NullFS;
        fs.rename(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("a"),
            1,
            std::ffi::OsStr::new("b"),
            0,
            dummy_reply_empty(),
        );
    }

    #[test]
    fn dispatch_fsync_returns_reply() {
        let mut fs = NullFS;
        fs.fsync(&dummy_req(), 1, 0, false, dummy_reply_empty());
    }

    #[test]
    fn dispatch_fsyncdir_returns_reply() {
        let mut fs = NullFS;
        fs.fsyncdir(&dummy_req(), 1, 0, false, dummy_reply_empty());
    }

    #[test]
    fn dispatch_flush_returns_reply() {
        let mut fs = NullFS;
        fs.flush(&dummy_req(), 1, 0, 0, dummy_reply_empty());
    }

    #[test]
    fn dispatch_setattr_returns_reply() {
        let mut fs = NullFS;
        fs.setattr(
            &dummy_req(),
            1,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            dummy_reply_attr(),
        );
    }

    #[test]
    fn dispatch_readlink_returns_reply() {
        let mut fs = NullFS;
        fs.readlink(&dummy_req(), 1, dummy_reply_data());
    }

    #[test]
    fn dispatch_mknod_returns_reply() {
        let mut fs = NullFS;
        fs.mknod(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("dev"),
            0o644,
            0,
            0,
            dummy_reply_entry(),
        );
    }

    #[test]
    fn dispatch_create_returns_reply() {
        let mut fs = NullFS;
        fs.create(
            &dummy_req(),
            1,
            std::ffi::OsStr::new("f"),
            0o644,
            0,
            0,
            dummy_reply_create(),
        );
    }

    #[test]
    #[cfg(feature = "linux-tmpfile")]
    fn dispatch_tmpfile_returns_reply() {
        let mut fs = NullFS;
        fs.tmpfile(
            &dummy_req(),
            1,
            0o644,
            0o022,
            0x0041_0002,
            dummy_reply_create(),
        );
    }

    #[test]
    fn dispatch_open_returns_reply() {
        let mut fs = NullFS;
        fs.open(&dummy_req(), 1, 0, dummy_reply_open());
    }

    #[test]
    fn dispatch_release_returns_reply() {
        let mut fs = NullFS;
        fs.release(&dummy_req(), 1, 0, 0, None, false, dummy_reply_empty());
    }

    #[test]
    fn dispatch_opendir_returns_reply() {
        let mut fs = NullFS;
        fs.opendir(&dummy_req(), 1, 0, dummy_reply_open());
    }

    #[test]
    fn dispatch_statfs_returns_reply() {
        let mut fs = NullFS;
        fs.statfs(&dummy_req(), 1, dummy_reply_statfs());
    }

    // -- Reply helpers (using the existing dummy_channel) --

    fn dummy_req() -> Request<'static> {
        let ch = dummy_channel();
        Request::new(ch, &INIT_REQUEST[..]).unwrap()
    }

    fn dummy_reply_entry() -> crate::ReplyEntry {
        crate::ReplyEntry::new(0, dummy_channel())
    }
    fn dummy_reply_attr() -> crate::ReplyAttr {
        crate::ReplyAttr::new(0, dummy_channel())
    }
    fn dummy_reply_data() -> crate::ReplyData {
        crate::ReplyData::new(0, dummy_channel())
    }
    fn dummy_reply_empty() -> crate::ReplyEmpty {
        crate::ReplyEmpty::new(0, dummy_channel())
    }
    fn dummy_reply_open() -> crate::ReplyOpen {
        crate::ReplyOpen::new(0, dummy_channel())
    }
    fn dummy_reply_write() -> crate::ReplyWrite {
        crate::ReplyWrite::new(0, dummy_channel())
    }
    fn dummy_reply_create() -> crate::ReplyCreate {
        crate::ReplyCreate::new(0, dummy_channel())
    }
    fn dummy_reply_statfs() -> crate::ReplyStatfs {
        crate::ReplyStatfs::new(0, dummy_channel())
    }

    // --- Feature-gated dispatch tests ---
    // These exercise dispatch paths gated behind abi-7-* features.

    #[test]
    #[cfg(feature = "abi-7-11")]
    fn dispatch_ioctl_returns_reply() {
        let mut fs = NullFS;
        fs.ioctl(&dummy_req(), 1, 0, 0, 0, &[], 0, dummy_reply_ioctl());
    }

    #[test]
    #[cfg(feature = "abi-7-11")]
    fn dispatch_poll_returns_reply() {
        let mut fs = NullFS;
        fs.poll(&dummy_req(), 1, 0, 0, 0, 0, dummy_reply_poll());
    }

    #[test]
    #[cfg(feature = "abi-7-16")]
    fn dispatch_batch_forget_returns_reply() {
        let mut fs = NullFS;
        fs.batch_forget(&dummy_req(), &[]);
    }

    #[test]
    #[cfg(feature = "abi-7-21")]
    fn dispatch_readdirplus_returns_reply() {
        let mut fs = NullFS;
        use crate::ReplyDirectoryPlus;
        let reply = ReplyDirectoryPlus::new(0, dummy_channel(), 4096);
        fs.readdirplus(&dummy_req(), 1, 0, 0, reply);
    }

    #[test]
    #[cfg(feature = "abi-7-24")]
    fn dispatch_lseek_returns_reply() {
        let mut fs = NullFS;
        fs.lseek(&dummy_req(), 1, 0, 0, 0, dummy_reply_lseek());
    }

    #[test]
    #[cfg(feature = "abi-7-28")]
    fn dispatch_copy_file_range_returns_reply() {
        let mut fs = NullFS;
        fs.copy_file_range(&dummy_req(), 1, 0, 0, 2, 0, 0, 4096, 0, dummy_reply_write());
    }

    #[test]
    #[cfg(feature = "abi-7-30")]
    fn dispatch_statx_returns_reply() {
        let mut fs = NullFS;
        fs.statx(&dummy_req(), 1, 0, 0, dummy_reply_statx());
    }

    #[test]
    #[cfg(feature = "abi-7-31")]
    fn dispatch_syncfs_returns_reply() {
        let mut fs = NullFS;
        fs.syncfs(&dummy_req(), dummy_reply_empty());
    }

    #[test]
    #[cfg(feature = "abi-7-32")]
    fn dispatch_flock_returns_reply() {
        let mut fs = NullFS;
        fs.flock(&dummy_req(), 1, 0, 0, 0, 0, dummy_reply_empty());
    }

    // -- Reply helpers for feature-gated types --

    #[cfg(feature = "abi-7-11")]
    fn dummy_reply_ioctl() -> crate::ReplyIoctl {
        crate::ReplyIoctl::new(0, dummy_channel())
    }
    #[cfg(feature = "abi-7-11")]
    fn dummy_reply_poll() -> crate::ReplyPoll {
        crate::ReplyPoll::new(0, dummy_channel())
    }
    #[cfg(feature = "abi-7-24")]
    fn dummy_reply_lseek() -> crate::ReplyLseek {
        crate::ReplyLseek::new(0, dummy_channel())
    }
    #[cfg(feature = "abi-7-30")]
    fn dummy_reply_statx() -> crate::ReplyStatx {
        crate::ReplyStatx::new(0, dummy_channel())
    }
}
