//! Filesystem session
//!
//! A session runs a filesystem implementation while it is being mounted to a specific mount
//! point. A session begins by mounting the filesystem and ends by unmounting it. While the
//! filesystem is mounted, the session loop receives, dispatches and replies to kernel requests
//! for filesystem operations under its mount point.

use libc::{EAGAIN, EINTR, ENODEV, ENOENT};
use log::{info, warn};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{io, ops::DerefMut};

use crate::abort::{AbortHandle, AbortRegistry};
use crate::ll::fuse_abi as abi;
use crate::request::Request;
use crate::Filesystem;
use crate::MountOption;
use crate::{channel::Channel, mnt::Mount};
#[cfg(feature = "abi-7-11")]
use crate::{channel::ChannelSender, notify::Notifier};

/// The max size of write requests from the kernel. The absolute minimum is 4k,
/// FUSE recommends at least 128k, max 16M. The FUSE default is 16M on macOS
/// and 128k on other systems.
pub const MAX_WRITE_SIZE: usize = 16 * 1024 * 1024;

/// Size of the buffer for reading a request from the kernel. Since the kernel may send
/// up to MAX_WRITE_SIZE bytes in a write request, we use that value plus some extra space.
const BUFFER_SIZE: usize = MAX_WRITE_SIZE + 4096;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SessionACL {
    All,
    RootAndOwner,
    Owner,
}

mod wait_policy;
use wait_policy::{Answer, Notice};

#[derive(Debug, Default)]
struct SessionReadiness {
    first: Mutex<Option<Notice<io::Error>>>,
    changed: Condvar,
}

// The join handle keeps the original error. Each waiter gets the same errno,
// or the kind and diagnostic text if this was not a syscall error.
fn copy_wait_error(error: &io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(errno) => io::Error::from_raw_os_error(errno),
        None => io::Error::new(error.kind(), error.to_string()),
    }
}

impl SessionReadiness {
    fn publish(&self, notice: Notice<io::Error>) {
        let mut state = self.first.lock().unwrap_or_else(|e| e.into_inner());
        if wait_policy::install(&mut state, notice) {
            self.changed.notify_all();
        }
    }

    fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        let start = Instant::now();
        let mut state = self
            .first
            .lock()
            .map_err(|_| io::Error::other("FUSE session readiness lock was poisoned"))?;
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            match wait_policy::observe(state.as_ref(), remaining.is_zero()) {
                Answer::Initialized => return Ok(true),
                Answer::Stopped(error) => return Err(copy_wait_error(error)),
                Answer::TimedOut => return Ok(false),
                Answer::Sleep => {
                    state = self
                        .changed
                        .wait_timeout(state, remaining)
                        .map_err(|_| io::Error::other("FUSE session readiness wait was poisoned"))?
                        .0;
                }
            }
        }
    }
}

/// The session data structure
#[derive(Debug)]
pub struct Session<FS: Filesystem> {
    /// Filesystem operation implementations
    pub(crate) filesystem: FS,
    /// Communication channel to the kernel driver
    ch: Channel,
    /// Handle to the mount.  Dropping this unmounts.
    mount: Arc<Mutex<Option<Mount>>>,
    /// Mount point
    mountpoint: PathBuf,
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
    /// Completion boundary for a background session's successful FUSE INIT.
    readiness: Arc<SessionReadiness>,
    /// True if the filesystem was destroyed (destroy operation done)
    pub(crate) destroyed: bool,
    /// Whether the WritebackCache mount option was set
    #[cfg(feature = "abi-7-23")]
    pub(crate) wants_writeback_cache: bool,
    /// Registry of in-flight abort handles keyed by request unique
    abort_registry: AbortRegistry,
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
        let _ = options; // suppress unused warning

        Ok(Session {
            filesystem,
            ch,
            mount: Arc::new(Mutex::new(Some(mount))),
            mountpoint: mountpoint.to_owned(),
            allowed,
            // SAFETY: geteuid() is always safe to call; it returns the effective UID of
            // the calling process with no side effects and no preconditions.
            session_owner: unsafe { libc::geteuid() },
            #[cfg(feature = "abi-7-23")]
            wants_writeback_cache,
            abort_registry: AbortRegistry::default(),
            proto_major: 0,
            proto_minor: 0,
            initialized: false,
            readiness: Arc::new(SessionReadiness::default()),
            destroyed: false,
        })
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
        // Buffer for receiving requests from the kernel. Only one is allocated and
        // it is reused immediately after dispatching to conserve memory and allocations.
        let mut buffer = vec![0; BUFFER_SIZE];
        let buf = aligned_sub_buf(
            buffer.deref_mut(),
            std::mem::align_of::<abi::fuse_in_header>(),
        );
        loop {
            // Read the next request from the given channel to kernel driver
            // The kernel driver makes sure that we get exactly one request per read
            match self.ch.receive(buf) {
                Ok(0) => {
                    eprintln!(
                        "FUSE session run loop exiting: read returned EOF on mount {}",
                        self.mountpoint.display()
                    );
                    break;
                }
                Ok(size) => match Request::new(self.ch.sender(), &buf[..size]) {
                    // Dispatch request
                    Some(req) => req.dispatch(self)?,
                    // Quit loop on illegal request
                    None => {
                        eprintln!(
                            "FUSE session run loop exiting: illegal/parse-failure request on mount {}",
                            self.mountpoint.display()
                        );
                        break;
                    }
                },
                Err(err) => match err.raw_os_error() {
                    // Operation interrupted. Accordingly to FUSE, this is safe to retry
                    Some(ENOENT) => continue,
                    // Interrupted system call, retry
                    Some(EINTR) => continue,
                    // Explicitly try again
                    Some(EAGAIN) => continue,
                    // Filesystem was unmounted, quit the loop
                    Some(ENODEV) => {
                        eprintln!(
                            "FUSE session run loop exiting: ENODEV (filesystem unmounted) on mount {}",
                            self.mountpoint.display()
                        );
                        // Diagnostic: read /proc/self/mountinfo to see if the
                        // mountpoint is still listed.  A present entry means the
                        // FUSE connection was aborted by the kernel while the
                        // mount remained registered; a missing entry means an
                        // external umount removed it.
                        Self::diagnose_enodev(&self.mountpoint.to_string_lossy());
                        break;
                    }
                    // Unhandled error
                    _ => {
                        eprintln!(
                            "FUSE session run loop exiting: read error on mount {}: {err}",
                            self.mountpoint.display()
                        );
                        return Err(err);
                    }
                },
            }
        }
        Ok(())
    }

    /// Diagnostic helper: when the session loop exits with ENODEV, check
    /// /proc/self/mountinfo to determine whether the mountpoint was externally
    /// unmounted or the kernel aborted the FUSE connection while the mount
    /// was still registered.
    fn diagnose_enodev(mountpoint: &str) {
        match std::fs::read_to_string("/proc/self/mountinfo") {
            Ok(mountinfo) => {
                let found = mountinfo
                    .lines()
                    .any(|line| line.split_whitespace().nth(4) == Some(mountpoint));
                if found {
                    eprintln!(
                        "ENODEV diagnostic: mountpoint {mountpoint} is still listed in /proc/self/mountinfo; kernel aborted FUSE connection"
                    );
                } else {
                    eprintln!(
                        "ENODEV diagnostic: mountpoint {mountpoint} is NOT in /proc/self/mountinfo; mount was externally unmounted"
                    );
                }
            }
            Err(e) => {
                eprintln!("ENODEV diagnostic: could not read /proc/self/mountinfo: {e}");
            }
        }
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

    pub(crate) fn mark_initialized(&mut self) {
        self.initialized = true;
        self.readiness.publish(Notice::Receipt);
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
        Notifier::new(self.ch.sender())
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
        if !self.destroyed {
            self.filesystem.destroy();
            self.destroyed = true;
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
    /// First INIT receipt or pre-INIT worker exit, shared with the session thread.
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
        let readiness = Arc::clone(&se.readiness);
        // Take the fuse_session, so that we can unmount it
        // Safety: Mutex lock is infallible unless the lock is poisoned by a panic
        // in another thread. Since this is the initialization path, no other
        // thread holds the lock.
        #[allow(clippy::unwrap_used)]
        let mount = std::mem::take(&mut *se.mount.lock().unwrap());
        let mount = mount.ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
        let mountpoint_captured = mountpoint.clone();
        let guard = thread::spawn(move || {
            let mut se = se;
            // Wrap the FUSE session run loop in catch_unwind so that a
            // panic inside the session thread (poisoned lock, assertion,
            // or any Rust-level failure) is converted into a stderr
            // diagnostic and an io::Error return instead of silently
            // aborting the thread.  Without this wrapper, a panic in the
            // session thread is invisible to the daemon is_finished()
            // detection because JoinHandle drops the panic payload when
            // the handle is leaked/dropped without a join.
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| se.run())) {
                Ok(result) => result,
                Err(panic_payload) => {
                    let msg: String = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                        (*s).to_string()
                    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "unknown panic payload".to_string()
                    };
                    eprintln!(
                        "FUSE session thread panicked on mount {}: {msg}",
                        mountpoint_captured.display()
                    );
                    Err(io::Error::other(format!(
                        "FUSE session thread panicked: {msg}"
                    )))
                }
            };
            // Publish before dropping the filesystem: teardown can block, but
            // this worker can no longer produce an INIT reply.
            let error = match &result {
                Ok(()) => io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "FUSE session ended before INIT reply completion",
                ),
                Err(error) => copy_wait_error(error),
            };
            se.readiness.publish(Notice::Exit(error));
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
    /// Returning `Ok(true)` means the callback accepted a matching ABI and
    /// the device write returned the complete INIT reply length. This does
    /// not promise that the mount is still live.
    /// `Ok(false)` means the deadline elapsed while startup was pending.
    /// If the worker exits first, return its error, or `UnexpectedEof` for a
    /// clean pre-INIT end. A later exit does not revoke a completed INIT.
    pub fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        self.readiness.wait_until_initialized(timeout)
    }

    /// Unmount the filesystem and join the background thread.
    pub fn join(self) {
        let Self {
            mountpoint,
            guard,
            readiness: _,
            #[cfg(feature = "abi-7-11")]
                sender: _,
            _mount,
        } = self;
        drop(_mount);
        match guard.join() {
            Ok(Ok(())) => {
                eprintln!(
                    "FUSE background session on {} exited normally (Ok)",
                    mountpoint.display()
                );
            }
            Ok(Err(e)) => {
                eprintln!(
                    "FUSE background session on {} exited with error: {e}",
                    mountpoint.display()
                );
            }
            Err(_) => {
                eprintln!(
                    "FUSE background session on {} panicked",
                    mountpoint.display()
                );
            }
        }
    }

    /// Returns an object that can be used to send notifications to the kernel
    #[cfg(feature = "abi-7-11")]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(self.sender.clone())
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
