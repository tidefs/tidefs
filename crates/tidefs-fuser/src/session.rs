//! Filesystem session
//!
//! A session runs a filesystem implementation while it is being mounted to a specific mount
//! point. A session begins by mounting the filesystem and ends by unmounting it. While the
//! filesystem is mounted, the session loop receives, dispatches and replies to kernel requests
//! for filesystem operations under its mount point.

use libc::{EAGAIN, EINTR, ENODEV, ENOENT};
use log::{info, warn};
use std::fmt;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use std::{io, ops::DerefMut};

use crate::abort::{AbortHandle, AbortRegistry};
#[cfg(target_os = "linux")]
use crate::{channel::SessionEvent, CompletionSources};
use crate::ll::fuse_abi as abi;
use crate::request::Request;
use crate::Filesystem;
use crate::MountOption;
use crate::{channel::Channel, mnt::Mount};
#[cfg(feature = "abi-7-11")]
use crate::{channel::ChannelSender, notify::Notifier};

#[cfg(all(test, target_os = "linux"))]
mod parked_reply_test;

#[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
type TestReceiveGate<FS> = fn(&mut FS, std::os::fd::BorrowedFd<'_>) -> io::Result<()>;

/// The max size of write requests from the kernel. The absolute minimum is 4k,
/// FUSE recommends at least 128k, max 16M. The FUSE default is 16M on macOS
/// and 128k on other systems.
pub const MAX_WRITE_SIZE: usize = 16 * 1024 * 1024;

/// Size of the buffer for reading a request from the kernel. Since the kernel may send
/// up to MAX_WRITE_SIZE bytes in a write request, we use that value plus some extra space.
const BUFFER_SIZE: usize = MAX_WRITE_SIZE + 4096;

struct DispatchDemand<'a>(&'a AtomicBool);

impl<'a> DispatchDemand<'a> {
    fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for DispatchDemand<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SessionACL {
    All,
    RootAndOwner,
    Owner,
}

#[derive(Debug, Default)]
pub(crate) struct SessionReadiness {
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub(crate) expire_only: std::sync::atomic::AtomicBool,
    carrier_failed: AtomicBool,
    loop_stopped: AtomicBool,
    initialized: Mutex<bool>,
    changed: Condvar,
}

impl SessionReadiness {
    fn mark_initialized(&self) {
        let mut initialized = match self.initialized.lock() {
            Ok(initialized) => initialized,
            Err(poisoned) => poisoned.into_inner(),
        };
        *initialized = true;
        self.changed.notify_all();
    }

    fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        let initialized = self
            .initialized
            .lock()
            .map_err(|_| io::Error::other("FUSE session readiness lock was poisoned"))?;
        let (initialized, _) = self
            .changed
            .wait_timeout_while(initialized, timeout, |initialized| !*initialized)
            .map_err(|_| io::Error::other("FUSE session readiness wait was poisoned"))?;
        Ok(*initialized)
    }
}

#[derive(Debug)]
pub(crate) struct DispatchState<FS: Filesystem> {
    /// Filesystem operation implementations
    pub(crate) filesystem: FS,
    /// Whether to restrict access to owner, root + owner, or unrestricted
    /// Used to implement allow_root and auto_unmount
    pub(crate) allowed: SessionACL,
    /// User that launched the fuser process
    pub(crate) session_owner: u32,
    /// FUSE protocol major version
    pub(crate) proto_major: u32,
    /// FUSE protocol minor version
    pub(crate) proto_minor: u32,
    /// True if the filesystem is initialized (init operation done)
    pub(crate) initialized: bool,
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub(crate) syncfs_requested: bool,
    /// Completion boundary for a background session's successful FUSE INIT.
    pub(crate) readiness: Arc<SessionReadiness>,
    /// Result of the single filesystem teardown, including a kernel DESTROY.
    pub(crate) destroy_result: Option<Result<(), i32>>,
    /// Whether the WritebackCache mount option was set
    #[cfg(feature = "abi-7-23")]
    pub(crate) wants_writeback_cache: bool,
    /// An exact guest persona and the maximum transfer size for that carrier.
    pub(crate) guest: Option<(u32, u32, u32)>,
    /// Registry of in-flight abort handles keyed by request unique
    abort_registry: AbortRegistry,
    #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
    pub(crate) test_interrupt_fsync: bool,
}

impl<FS: Filesystem> DispatchState<FS> {
    pub(crate) fn new(
        filesystem: FS,
        allowed: SessionACL,
        session_owner: u32,
        _wants_writeback_cache: bool,
        guest: Option<(u32, u32, u32)>,
    ) -> Self {
        Self {
            filesystem,
            allowed,
            session_owner,
            guest,
            abort_registry: AbortRegistry::default(),
            #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
            test_interrupt_fsync: false,
            proto_major: 0,
            proto_minor: 0,
            initialized: false,
            #[cfg(feature = "abi-7-23")]
            wants_writeback_cache: _wants_writeback_cache,
            #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
            syncfs_requested: false,
            readiness: Arc::new(SessionReadiness::default()),
            destroy_result: None,
        }
    }

    pub(crate) fn destroy_once(&mut self) {
        if self.destroy_result.is_none() {
            // If the callback unwinds, Drop must neither retry it nor mark
            // it successful. The background guard reports the panic.
            self.destroy_result = Some(Err(libc::EIO));
            self.destroy_result = Some(self.filesystem.destroy());
        }
    }

    pub(crate) fn restart_guest_mount(&mut self) {
        debug_assert!(self.guest.is_some() && self.destroy_result == Some(Ok(())));
        self.initialized = false;
        self.proto_major = 0;
        self.proto_minor = 0;
        self.readiness = Arc::new(SessionReadiness::default());
        self.abort_registry = AbortRegistry::default();
        #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
        {
            self.syncfs_requested = false;
        }
        self.destroy_result = None;
    }

    /// Register a blocking operation and obtain an [`AbortHandle`].
    ///
    /// The caller should poll `handle.is_aborted()` inside any wait/retry
    /// loop and return `EINTR` when signalled.
    pub fn register_abort(&mut self, unique: u64) -> AbortHandle {
        self.abort_registry.register(unique)
    }

    /// Return a shared handle for clearing an abort registration when a
    /// deferred reply is sent.
    pub(crate) fn abort_registry(&self) -> AbortRegistry {
        self.abort_registry.clone()
    }

    /// Signal and remove the abort handle for `unique`.
    ///
    /// Called when the kernel delivers FUSE_INTERRUPT for the given
    /// request.  Returns `true` when a handle was found and signalled.
    pub(crate) fn signal_abort(&mut self, unique: u64) -> bool {
        self.abort_registry.signal(unique)
    }

    pub(crate) fn mark_initialized(&self) {
        self.readiness.mark_initialized();
    }
}

impl<FS: Filesystem> Drop for DispatchState<FS> {
    fn drop(&mut self) {
        // The host Session reports its own outcome, while a generic guest
        // dispatcher also needs to retire its in-memory state when dropped.
        if self.guest.is_some() {
            self.destroy_once();
        }
    }
}

/// A mounted host kernel session.
#[derive(Debug)]
pub struct Session<FS: Filesystem> {
    dispatch: DispatchState<FS>,
    /// Communication channel to the kernel driver
    ch: Channel,
    /// Handle to the mount.  Dropping this unmounts.
    mount: Arc<Mutex<Option<Mount>>>,
    /// Mount point
    mountpoint: PathBuf,
}

impl<FS: Filesystem> Session<FS> {
    /// Create a new session by mounting the given filesystem to the given mountpoint
    pub fn new(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
    ) -> io::Result<Session<FS>> {
        info!("Mounting {}", mountpoint.display());
        // If AutoUnmount is requested, but not AllowRoot or AllowOther we enforce the ACL
        // ourself and implicitly set AllowOther because fusermount needs allow_root or allow_other
        // to handle the auto_unmount option
        let (file, mount) = if options.contains(&MountOption::AutoUnmount)
            && !(options.contains(&MountOption::AllowRoot)
                || options.contains(&MountOption::AllowOther))
        {
            warn!("Given auto_unmount without allow_root or allow_other; adding allow_other, with userspace permission handling");
            let mut modified_options = options.to_vec();
            modified_options.push(MountOption::AllowOther);
            Mount::new(mountpoint, &modified_options)?
        } else {
            Mount::new(mountpoint, options)?
        };

        Ok(Self::with_channel(filesystem, mountpoint, options, file, Some(mount)))
    }

    /// Attach a blocking Linux session and serve until its stop descriptor
    /// is readable or the kernel disconnects. Only the operator can unmount
    /// this session; stopping or dropping it just closes the FUSE channel.
    #[cfg(target_os = "linux")]
    pub fn serve_with_operator_unmount(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
        stop: BorrowedFd<'_>,
    ) -> io::Result<()> {
        info!("Mounting {}", mountpoint.display());
        let file = crate::mnt::mount_for_operator(mountpoint, options)?;
        Self::with_channel(filesystem, mountpoint, options, file, None).run_inner(Some(stop))
    }

    fn with_channel(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
        file: Arc<std::fs::File>,
        mount: Option<Mount>,
    ) -> Self {
        let ch = Channel::new(file);
        let allowed = if options.contains(&MountOption::AllowRoot) {
            SessionACL::RootAndOwner
        } else if options.contains(&MountOption::AllowOther) {
            SessionACL::All
        } else {
            SessionACL::Owner
        };
        #[cfg(feature = "abi-7-23")]
        let wants_writeback_cache = options.contains(&MountOption::WritebackCache);
        #[cfg(not(feature = "abi-7-23"))]
        let wants_writeback_cache = false; // suppress unused warning

        Session {
            dispatch: DispatchState::new(
                filesystem,
                allowed,
                unsafe { libc::geteuid() },
                wants_writeback_cache,
                None,
            ),
            ch,
            mount: Arc::new(Mutex::new(mount)),
            mountpoint: mountpoint.to_owned(),
        }
    }

    /// Return path of the mounted filesystem
    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    /// Run the session loop that receives kernel requests and dispatches them to method
    /// calls into the filesystem. This read-dispatch-loop is non-concurrent to prevent
    /// having multiple buffers (which take up much memory), but the filesystem methods
    /// may run concurrent by spawning threads.
    pub fn run(&mut self) -> io::Result<()> {
        self.run_inner(None)
    }

    fn run_inner(&mut self, stop: Option<BorrowedFd<'_>>) -> io::Result<()> {
        let run = self.run_loop(
            stop,
            #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
            None,
        );
        // Destroy can wait behind another carrier's startup. Readiness must
        // reflect the stopped request loop before teardown completes.
        self.dispatch.readiness.loop_stopped.store(true, Ordering::Release);
        if let Err(err) = &run {
            // A stopped session must reach destroy and return to the holder
            // even if its Linux stderr pipe has no reader making progress.
            tidefs_diagnostic_output::message(format_args!(
                "FUSE session run loop exiting on mount {}: {err}",
                self.mountpoint.display()
            ));
        }
        self.dispatch.destroy_once();
        let destroy = self
            .dispatch
            .destroy_result
            .expect("FUSE teardown completed");
        let destroy = destroy.map_err(|errno| {
            io::Error::other(format!(
                "FUSE filesystem teardown: {}",
                io::Error::from_raw_os_error(errno)
            ))
        });
        match (run, destroy) {
            (Err(run), Err(destroy)) => {
                Err(io::Error::other(format!("{run}; additionally {destroy}")))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    /// Run the native loop with a pre-receive callback for private carrier tests.
    #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
    #[doc(hidden)]
    pub fn run_with_test_receive_gate(&mut self, gate: TestReceiveGate<FS>) -> io::Result<()> {
        self.dispatch.test_interrupt_fsync = true;
        let result = self.run_loop(None, Some(gate));
        self.dispatch.test_interrupt_fsync = false;
        result
    }

    fn run_loop(
        &mut self,
        stop: Option<BorrowedFd<'_>>,
        #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
        receive_gate: Option<TestReceiveGate<FS>>,
    ) -> io::Result<()> {
        let demand = self.dispatch.filesystem.request_demand();
        // Buffer for receiving requests from the kernel. Only one is allocated and
        // it is reused immediately after dispatching to conserve memory and allocations.
        let mut buffer = vec![0; BUFFER_SIZE];
        let buf = aligned_sub_buf(
            buffer.deref_mut(),
            std::mem::align_of::<abi::fuse_in_header>(),
        );
        #[cfg(target_os = "linux")]
        let (mut polling, mut prefer_kernel) = (false, false);
        // A single native receiver owns these frames. Four maximum-sized
        // requests are the entire extra memory envelope. No slot or copy is
        // used when the filesystem does not suspend an exclusive owner.
        #[cfg(target_os = "linux")]
        const FOLLOWERS: usize = 4;
        #[cfg(target_os = "linux")]
        let mut deferred: std::collections::VecDeque<(Option<u64>, Box<[u8]>)> = Default::default();
        #[cfg(target_os = "linux")]
        let mut read_trace = std::env::var_os("TIDEFS_QA_NATIVE_ATTRIBUTION").map(|_| [0usize; 3]);
        loop {
            #[cfg(target_os = "linux")]
            {
                let held = self.dispatch.filesystem.holds_native_owner_turn();
                if !held && self.dispatch.destroy_result.is_none() {
                    if let Some((_, frame)) = deferred.pop_front() {
                        buf[..frame.len()].copy_from_slice(&frame);
                        let req = Request::from_receive_buffer(self.ch.sender(), buf, frame.len())
                            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid deferred FUSE request"))?;
                        let _demand = demand.as_deref().map(DispatchDemand::enter);
                        req.dispatch(&mut self.dispatch);
                        continue;
                    }
                }
                let sources = if self.dispatch.initialized && self.dispatch.destroy_result.is_none() {
                    self.dispatch.filesystem.completion_sources()
                } else {
                    CompletionSources::default()
                };
                if !polling && (stop.is_some() || sources.reads.iter().any(Option::is_some) || sources.write.is_some() || sources.body.is_some()
                    || sources.deadline.is_some())
                {
                    // A request can disappear between poll and read. Yield back
                    // to poll on EAGAIN, even after the last completion.
                    self.ch.set_nonblocking()?;
                    polling = true;
                }
                if polling {
                    match self.ch.wait_for_event(stop, sources, prefer_kernel, !held || deferred.len() < FOLLOWERS)? {
                        SessionEvent::Stop => break,
                        SessionEvent::Kernel => prefer_kernel = false,
                        SessionEvent::Completion(ready) => {
                            prefer_kernel = true;
                            let _demand = demand.as_deref().map(DispatchDemand::enter);
                            if self.dispatch.filesystem.complete_ready(ready)? {
                                if let Some((Some(_), frame)) = deferred.front() {
                                    // Use the aligned receive buffer for the typed decoder.
                                    // Retry only the existing head, never a younger frame.
                                    buf[..frame.len()].copy_from_slice(frame);
                                    let req = Request::new(self.ch.sender(), &buf[..frame.len()])
                                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid deferred FUSE request"))?;
                                    if req.try_overlap_during_native_turn(&mut self.dispatch) {
                                        deferred.pop_front();
                                    }
                                }
                            }
                            continue;
                        }
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            if let Some(fd) = stop {
                if !self.ch.request_ready(fd)? {
                    break;
                }
            }
            #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
            if let Some(gate) = receive_gate {
                gate(&mut self.dispatch.filesystem, self.ch.test_fd())?;
            }
            // Read the next request from the given channel to kernel driver
            // The kernel driver makes sure that we get exactly one request per read
            match self.ch.receive(buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "FUSE device closed",
                    ))
                }
                Ok(size) => {
                    #[cfg(target_os = "linux")]
                    if self.dispatch.filesystem.holds_native_owner_turn() {
                        let req = Request::new(self.ch.sender(), &buf[..size]).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "invalid FUSE request during owner turn")
                        })?;
                        let is_read = req.is_native_read();
                        if let Some(counts) = read_trace.as_mut().filter(|_| is_read) {
                            counts[if deferred.is_empty() { 1 } else { 2 }] += 1;
                        }
                        if !deferred.is_empty() {
                            if let Some(target) = req.deferred_read_interrupt_target(&self.dispatch) {
                                if let Some(index) = deferred.iter().position(|(read, _)| *read == Some(target)) {
                                    // This READ was received but never started. Remove only its
                                    // frame and reply to the original unique, not the interrupt.
                                    deferred.remove(index);
                                    use crate::reply::{Reply as _, ReplyEmpty};
                                    ReplyEmpty::new(target, self.ch.sender()).error(EINTR);
                                    continue;
                                }
                            }
                        }
                        if !req.bypasses_native_owner_turn() {
                            if deferred.is_empty() {
                                let _demand = demand.as_deref().map(DispatchDemand::enter);
                                if req.try_overlap_during_native_turn(&mut self.dispatch) {
                                    continue;
                                }
                            }
                            debug_assert!(deferred.len() < FOLLOWERS);
                            deferred.push_back((is_read.then(|| req.unique()), buf[..size].into()));
                            continue;
                        }
                    }
                    match Request::from_receive_buffer(self.ch.sender(), buf, size) {
                    // Dispatch request
                    Some(req) => {
                        #[cfg(target_os = "linux")]
                        let is_read = req.is_native_read();
                        if let Some(counts) = read_trace.as_mut().filter(|_| is_read) {
                            counts[0] += 1;
                        }
                        let _demand = demand.as_deref().map(DispatchDemand::enter);
                        req.dispatch(&mut self.dispatch);
                    }
                    None => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid FUSE request",
                        ))
                    }
                    }
                }
                Err(err) => match err.raw_os_error() {
                    // Operation interrupted. Accordingly to FUSE, this is safe to retry
                    Some(ENOENT) => continue,
                    // Interrupted system call, retry
                    Some(EINTR) => continue,
                    // Explicitly try again
                    Some(EAGAIN) => continue,
                    // Normal unmount. If abort errors were negotiated, an
                    // aborted Linux connection instead reports ECONNABORTED.
                    Some(ENODEV) => break,
                    // Linux may report ECONNABORTED when unmount closes the
                    // processing queue after a read has selected a request.
                    // Read the same device once more. A disconnected input
                    // queue returns ENODEV on unmount, but keeps returning
                    // ECONNABORTED after a negotiated fusectl abort.
                    #[cfg(target_os = "linux")]
                    Some(libc::ECONNABORTED)
                        if self.ch.receive(buf).err().and_then(|next| next.raw_os_error())
                            == Some(ENODEV) => break,
                    // Unhandled error
                    _ => return Err(err),
                },
            }
        }
        #[cfg(target_os = "linux")]
        if let Some([outside, considered, behind]) = read_trace {
            eprintln!("qa-native-read-intake {outside} {considered} {behind}");
        }
        Ok(())
    }

    /// Register a blocking operation and obtain an [`AbortHandle`].
    ///
    /// The caller should poll `handle.is_aborted()` inside any wait/retry
    /// loop and return `EINTR` when signalled.
    pub fn register_abort(&mut self, unique: u64) -> AbortHandle {
        self.dispatch.register_abort(unique)
    }

    /// Unmount the filesystem
    /// Safety: Mutex lock on mount handle. Since this is called
    /// from the owning Session, no other thread can poison this lock.
    #[allow(clippy::unwrap_used)]
    pub fn unmount(&mut self) {
        drop(std::mem::take(&mut *self.mount.lock().unwrap()));
    }

    /// Returns an object that can be used to send notifications to the kernel
    #[cfg(feature = "abi-7-11")]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(self.ch.sender(), Arc::clone(&self.dispatch.readiness))
    }
}

fn aligned_sub_buf(buf: &mut [u8], alignment: usize) -> &mut [u8] {
    let off = alignment - (buf.as_ptr() as usize) % alignment;
    if off == alignment {
        buf
    } else {
        &mut buf[off..]
    }
}

impl<FS: 'static + Filesystem + Send> Session<FS> {
    /// Run the session loop in a background thread
    pub fn spawn(self) -> io::Result<BackgroundSession> {
        BackgroundSession::new(self)
    }
}

impl<FS: Filesystem> Drop for Session<FS> {
    fn drop(&mut self) {
        self.dispatch.readiness.loop_stopped.store(true, Ordering::Release);
        if self.dispatch.destroy_result.is_none() {
            self.dispatch.destroy_once();
            if let Some(Err(errno)) = self.dispatch.destroy_result {
                warn!(
                    "FUSE filesystem teardown at {}: {}",
                    self.mountpoint().display(),
                    io::Error::from_raw_os_error(errno)
                );
            }
        }
        info!("Unmounted {}", self.mountpoint().display());
    }
}

/// The background session data structure
pub struct BackgroundSession {
    /// Path of the mounted filesystem
    pub mountpoint: PathBuf,
    /// Thread guard of the background session
    pub guard: JoinHandle<io::Result<()>>,
    /// Successful kernel FUSE INIT completion shared with the session thread.
    readiness: Arc<SessionReadiness>,
    /// Object for creating Notifiers for client use
    #[cfg(feature = "abi-7-11")]
    sender: ChannelSender,
    /// Ensures the filesystem is unmounted when the session ends
    _mount: Mount,
}

impl BackgroundSession {
    /// Create a new background session for the given session by running its
    /// session loop in a background thread. If the returned handle is dropped,
    /// the filesystem is unmounted and the given session ends.
    pub fn new<FS: Filesystem + Send + 'static>(se: Session<FS>) -> io::Result<BackgroundSession> {
        let mountpoint = se.mountpoint().to_path_buf();
        #[cfg(feature = "abi-7-11")]
        let sender = se.ch.sender();
        let readiness = Arc::clone(&se.dispatch.readiness);
        // Take the fuse_session, so that we can unmount it
        // Safety: Mutex lock is infallible unless the lock is poisoned by a panic
        // in another thread. Since this is the initialization path, no other
        // thread holds the lock.
        #[allow(clippy::unwrap_used)]
        let mount = std::mem::take(&mut *se.mount.lock().unwrap());
        let mount = mount.ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
        let thread_readiness = Arc::clone(&readiness);
        let guard = thread::spawn(move || {
            // Include filesystem destruction in the session's terminal result.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut se = se;
                se.run()
            }))
            .unwrap_or_else(|_| Err(io::Error::other("FUSE session thread panicked")));
            if result.is_err() {
                thread_readiness
                    .carrier_failed
                    .store(true, Ordering::Release);
            }
            result
        });
        Ok(BackgroundSession {
            mountpoint,
            guard,
            readiness,
            #[cfg(feature = "abi-7-11")]
            sender,
            _mount: mount,
        })
    }

    /// Wait until the kernel FUSE INIT request has been accepted.
    ///
    /// Returning `Ok(true)` means the filesystem's `init` callback succeeded.
    /// `Ok(false)` means the timeout elapsed first. A caller should also inspect
    /// [`Self::guard`] when distinguishing a slow handshake from early exit.
    pub fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        self.readiness.wait_until_initialized(timeout)
    }

    /// Report a terminal carrier error without taking ownership of the session.
    pub fn carrier_failed(&self) -> bool {
        self.readiness.carrier_failed.load(Ordering::Acquire)
    }

    /// Report that the request loop has stopped, even if teardown is pending.
    pub fn request_loop_stopped(&self) -> bool {
        self.readiness.loop_stopped.load(Ordering::Acquire)
    }

    /// Unmount, join the background thread and return its terminal result.
    pub fn join(self) -> io::Result<()> {
        let Self {
            mountpoint,
            guard,
            readiness: _,
            #[cfg(feature = "abi-7-11")]
                sender: _,
            _mount,
        } = self;
        drop(_mount);
        let result = guard
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("FUSE session thread panicked")));
        if let Err(error) = &result {
            eprintln!(
                "FUSE background session on {} exited with error: {error}",
                mountpoint.display()
            );
        }
        result
    }

    /// Returns an object that can be used to send notifications to the kernel
    #[cfg(feature = "abi-7-11")]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(self.sender.clone(), Arc::clone(&self.readiness))
    }
}

// replace with #[derive(Debug)] if Debug ever gets implemented for
// thread_scoped::JoinGuard
impl fmt::Debug for BackgroundSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(
            f,
            "BackgroundSession {{ mountpoint: {:?}, guard: JoinGuard<()> }}",
            self.mountpoint
        )
    }
}
