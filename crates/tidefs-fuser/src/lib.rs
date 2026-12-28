// Clippy: deny unwrap_used in production code (allowed in tests)
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

//! FUSE userspace library implementation
#![deny(dead_code)]
#![deny(unused_imports)]
//!
//! This is an improved rewrite of the FUSE userspace library (lowlevel interface) to fully take
//! advantage of Rust's architecture. The only thing we rely on in the real libfuse are mount
//! and unmount calls which are needed to establish a fd to talk to the kernel driver.

#![deny(clippy::all)]
// clippy::pedantic is allowed for now; future chunks should whittle down this
// allow list by fixing one pedantic lint group at a time (doc_markdown, casts, etc.).
// The deny(clippy::all) above ensures that any standard clippy warning introduced
// by active opcode work (#4378 reply builder, #4386 SYNCFS) will fail the build.
#![allow(clippy::pedantic)]
#![warn(missing_docs, missing_debug_implementations, rust_2018_idioms)]

use libc::{c_int, ENOSYS};
use log::{debug, warn};
#[cfg(feature = "serializable")]
use serde::{Deserialize, Serialize};
use std::convert::AsRef;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
#[cfg(feature = "abi-7-23")]
use std::time::Duration;
use std::time::SystemTime;

use crate::ll::fuse_abi::consts::*;
pub use crate::ll::fuse_abi::FUSE_ROOT_ID;
pub use crate::ll::{fuse_abi::consts, TimeOrNow};
use crate::mnt::mount_options::check_option_conflicts;
use crate::session::MAX_WRITE_SIZE;
pub use crate::trace::{errno_name, opcode_name, FuseErrorCounters, ERROR_COUNTERS};
pub use abort::AbortHandle;
#[cfg(feature = "abi-7-16")]
pub use ll::fuse_abi::fuse_forget_one;
pub use mnt::mount_options::MountOption;
#[cfg(feature = "abi-7-11")]
pub use notify::Notifier;
#[cfg(feature = "abi-7-11")]
pub use reply::ReplyPoll;
#[cfg(feature = "abi-7-30")]
pub use reply::ReplyStatx;
#[cfg(target_os = "macos")]
pub use reply::ReplyXTimes;
pub use reply::ReplyXattr;
pub use reply::{
    CapturingSender, Reply, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry, ReplyOpen, ReplySender,
};
pub use reply::{
    DirectoryEntryTtls, ReplyBmap, ReplyCreate, ReplyDirectory, ReplyDirectoryPlus, ReplyIoctl,
    ReplyLock, ReplyLseek, ReplyStatfs, ReplyWrite,
};
pub use request::Request;
pub use session::{BackgroundSession, Session};
#[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
mod guest_session;
#[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
pub use guest_session::GuestSession;
#[cfg(feature = "abi-7-28")]
use std::cmp::max;
#[cfg(feature = "abi-7-13")]
use std::cmp::min;

pub mod abort;
pub mod access;
mod channel;
pub mod copy_file_range;
pub mod create;
pub mod destroy;
pub mod errno;
pub mod error_mapping;
pub mod fallocate;
pub mod flush;
pub mod forget;
pub mod fsync;
pub mod fsyncdir;
pub mod getattr;
pub mod link;
mod ll;
pub mod lookup;
pub mod lseek;
pub mod mkdir;
pub mod mknod;
mod mnt;
#[cfg(feature = "abi-7-11")]
mod notify;
pub mod open;
pub mod opendir;
pub mod read;
pub mod readdir;
pub mod readlink;
pub mod release;
pub mod releasedir;
pub mod rename;
mod reply;
mod request;
pub mod rmdir;
mod session;
pub mod setattr;
pub mod statfs;
pub mod symlink;
pub mod syncfs;
pub mod tmpfile;
mod trace;
pub mod truncate;
pub mod unlink;
pub mod write;
pub mod xattr;

/// We generally support async reads
#[cfg(all(not(target_os = "macos"), not(feature = "abi-7-10")))]
const INIT_FLAGS: u32 = FUSE_ASYNC_READ;
#[cfg(all(not(target_os = "macos"), feature = "abi-7-10"))]
const INIT_FLAGS: u32 = FUSE_ASYNC_READ | FUSE_BIG_WRITES;
// Review debt TFR-016: Add FUSE_EXPORT_SUPPORT

/// On macOS, we additionally support case insensitiveness, volume renames and xtimes
/// Review debt TFR-016: we should eventually let the filesystem implementation decide which flags to set
#[cfg(target_os = "macos")]
const INIT_FLAGS: u32 = FUSE_ASYNC_READ | FUSE_CASE_INSENSITIVE | FUSE_VOL_RENAME | FUSE_XTIMES;
// Review debt TFR-016: Add FUSE_EXPORT_SUPPORT and FUSE_BIG_WRITES (requires ABI 7.10)

const fn default_init_flags(#[allow(unused_variables)] capabilities: u32) -> u32 {
    #[allow(unused_mut)]
    let mut flags = INIT_FLAGS;
    #[cfg(all(target_os = "linux", feature = "abi-7-27"))]
    {
        // Request a distinct errno for abort rather than treating it as unmount.
        flags |= capabilities & FUSE_ABORT_ERROR;
    }
    #[cfg(feature = "abi-7-28")]
    {
        flags |= capabilities & FUSE_MAX_PAGES;
    }
    flags
}

/// File types
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(feature = "serializable", derive(Serialize, Deserialize))]
pub enum FileType {
    /// Named pipe (S_IFIFO)
    NamedPipe,
    /// Character device (S_IFCHR)
    CharDevice,
    /// Block device (S_IFBLK)
    BlockDevice,
    /// Directory (S_IFDIR)
    Directory,
    /// Regular file (S_IFREG)
    RegularFile,
    /// Symbolic link (S_IFLNK)
    Symlink,
    /// Unix domain socket (S_IFSOCK)
    Socket,
}

/// File attributes
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serializable", derive(Serialize, Deserialize))]
pub struct FileAttr {
    /// Inode number
    pub ino: u64,
    /// Size in bytes
    pub size: u64,
    /// Size in blocks
    pub blocks: u64,
    /// Time of last access
    pub atime: SystemTime,
    /// Time of last modification
    pub mtime: SystemTime,
    /// Time of last change
    pub ctime: SystemTime,
    /// Time of creation (macOS only)
    pub crtime: SystemTime,
    /// Kind of file (directory, file, pipe, etc)
    pub kind: FileType,
    /// Permissions
    pub perm: u16,
    /// Number of hard links
    pub nlink: u32,
    /// User id
    pub uid: u32,
    /// Group id
    pub gid: u32,
    /// Rdev
    pub rdev: u32,
    /// Block size
    pub blksize: u32,
    /// Flags (macOS only, see chflags(2))
    pub flags: u32,
}

/// Configuration of the fuse kernel module connection
#[derive(Debug)]
pub struct KernelConfig {
    capabilities: u32,
    requested: u32,
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    no_flush_supported: bool,
    #[cfg(all(target_os = "linux", feature = "abi-7-28"))]
    cache_dir_supported: bool,
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    syncfs_offered: bool,
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    syncfs_requested: bool,
    max_readahead: u32,
    max_max_readahead: u32,
    #[cfg(feature = "abi-7-13")]
    max_background: u16,
    #[cfg(feature = "abi-7-13")]
    congestion_threshold: Option<u16>,
    max_write: u32,
    #[cfg(feature = "abi-7-23")]
    time_gran: Duration,
    #[cfg(feature = "abi-7-23")]
    wants_writeback_cache: bool,
}

impl KernelConfig {
    fn new(capabilities: u32, max_readahead: u32, _kernel: ll::Version) -> Self {
        Self {
            capabilities,
            requested: default_init_flags(capabilities),
            #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
            no_flush_supported: _kernel.major() == ll::fuse_abi::FUSE_KERNEL_VERSION
                && _kernel.minor() >= 35,
            #[cfg(all(target_os = "linux", feature = "abi-7-28"))]
            cache_dir_supported: _kernel.major() == ll::fuse_abi::FUSE_KERNEL_VERSION
                && _kernel.minor() >= 28,
            #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
            syncfs_offered: false,
            #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
            syncfs_requested: false,
            max_readahead,
            max_max_readahead: max_readahead,
            #[cfg(feature = "abi-7-13")]
            max_background: 16,
            #[cfg(feature = "abi-7-13")]
            congestion_threshold: None,
            // use a max write size that fits into the session's buffer
            max_write: MAX_WRITE_SIZE as u32,
            // 1ns means nano-second granularity.
            #[cfg(feature = "abi-7-23")]
            time_gran: Duration::new(0, 1),
            #[cfg(feature = "abi-7-23")]
            wants_writeback_cache: false,
        }
    }

    /// Set the timestamp granularity
    ///
    /// Must be a power of 10 nanoseconds. i.e. 1s, 0.1s, 0.01s, 1ms, 0.1ms...etc
    ///
    /// On success returns the previous value. On error returns the nearest value which will succeed
    #[cfg(feature = "abi-7-23")]
    pub fn set_time_granularity(&mut self, value: Duration) -> Result<Duration, Duration> {
        if value.as_nanos() == 0 {
            return Err(Duration::new(0, 1));
        }
        if value.as_secs() > 1 || (value.as_secs() == 1 && value.subsec_nanos() > 0) {
            return Err(Duration::new(1, 0));
        }
        let mut power_of_10 = 1;
        while power_of_10 < value.as_nanos() {
            if value.as_nanos() < power_of_10 * 10 {
                // value must not be a power of ten, since power_of_10 < value < power_of_10 * 10
                return Err(Duration::new(0, power_of_10 as u32));
            }
            power_of_10 *= 10;
        }
        let previous = self.time_gran;
        self.time_gran = value;
        Ok(previous)
    }

    /// Set the maximum write size for a single request
    ///
    /// On success returns the previous value. On error returns the nearest value which will succeed
    pub fn set_max_write(&mut self, value: u32) -> Result<u32, u32> {
        if value == 0 {
            return Err(1);
        }
        if value > MAX_WRITE_SIZE as u32 {
            return Err(MAX_WRITE_SIZE as u32);
        }
        let previous = self.max_write;
        self.max_write = value;
        Ok(previous)
    }

    #[cfg(target_os = "linux")]
    fn set_native_io_ceiling(&mut self, value: u32) -> Result<(), u32> {
        self.set_max_write(value)?;
        self.max_readahead = self.max_readahead.min(value);
        Ok(())
    }

    /// Set the maximum readahead size
    ///
    /// On success returns the previous value. On error returns the nearest value which will succeed
    pub fn set_max_readahead(&mut self, value: u32) -> Result<u32, u32> {
        if value == 0 {
            return Err(1);
        }
        if value > self.max_max_readahead {
            return Err(self.max_max_readahead);
        }
        let previous = self.max_readahead;
        self.max_readahead = value;
        Ok(previous)
    }

    /// Add a set of capabilities.
    ///
    /// On success returns Ok, else return bits of capabilities not supported when capabilities you provided are not all supported by kernel.
    pub fn add_capabilities(&mut self, capabilities_to_add: u32) -> Result<(), u32> {
        if capabilities_to_add & self.capabilities != capabilities_to_add {
            return Err(capabilities_to_add - (capabilities_to_add & self.capabilities));
        }
        self.requested |= capabilities_to_add;
        Ok(())
    }

    /// Can an OPENDIR reply request kernel listing retention?
    #[cfg(all(target_os = "linux", feature = "abi-7-28"))]
    pub fn supports_cache_dir(&self) -> bool {
        self.cache_dir_supported
    }

    /// Can an open omit FLUSH without bypassing writeback or remote locks?
    /// Call during INIT. Don't request writeback or remote locks after opting in.
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub fn supports_no_flush(&self) -> bool {
        self.no_flush_supported
            && self.requested & (FUSE_WRITEBACK_CACHE | FUSE_POSIX_LOCKS | FUSE_FLOCK_LOCKS) == 0
    }

    /// Request mount-wide sync callbacks if the Linux kernel offers them.
    /// Call only when `Filesystem::syncfs` implements a durable barrier.
    /// The kernel controls whether this privileged capability is available.
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub fn request_syncfs(&mut self) -> bool {
        self.syncfs_requested = self.syncfs_offered;
        self.syncfs_requested
    }

    /// Enable the kernel writeback cache.
    ///
    /// When enabled, the kernel buffers writes and sends them
    /// asynchronously with the `FUSE_WRITE_CACHE` flag set,
    /// reducing userspace round-trips for write workloads.
    ///
    /// Requires feature `abi-7-23` (FUSE protocol 7.23, Linux 4.2+).
    #[cfg(feature = "abi-7-23")]
    pub fn add_writeback_cache(&mut self) {
        self.wants_writeback_cache = true;
        self.requested |= crate::ll::fuse_abi::consts::FUSE_WRITEBACK_CACHE;
    }

    /// Returns `true` when the kernel writeback cache is enabled.
    #[cfg(feature = "abi-7-23")]
    #[must_use]
    pub fn writeback_cache_enabled(&self) -> bool {
        self.wants_writeback_cache
    }

    /// Validate FUSE `write_flags` against the kernel config's writeback-cache setting.
    ///
    /// Delegates to [`crate::write::validate_write_flags`] using this config's
    /// [`writeback_cache_enabled`](Self::writeback_cache_enabled) flag.
    ///
    /// Requires feature `abi-7-9` (for `FUSE_WRITE_CACHE` etc.) and
    /// `abi-7-23` (for the writeback-cache negotiation flag).
    #[cfg(all(feature = "abi-7-9", feature = "abi-7-23"))]
    pub fn validate_write_flags(&self, write_flags: u32) -> Result<(), c_int> {
        crate::write::validate_write_flags(write_flags, self.wants_writeback_cache)
    }

    /// Set the maximum number of pending background requests. Such as readahead requests.
    ///
    /// On success returns the previous value. On error returns the nearest value which will succeed
    #[cfg(feature = "abi-7-13")]
    pub fn set_max_background(&mut self, value: u16) -> Result<u16, u16> {
        if value == 0 {
            return Err(1);
        }
        let previous = self.max_background;
        self.max_background = value;
        Ok(previous)
    }

    /// Set the threshold of background requests at which the kernel will consider the filesystem
    /// request queue congested. (it may then switch to sleeping instead of spin-waiting, for example)
    ///
    /// On success returns the previous value. On error returns the nearest value which will succeed
    #[cfg(feature = "abi-7-13")]
    pub fn set_congestion_threshold(&mut self, value: u16) -> Result<u16, u16> {
        if value == 0 {
            return Err(1);
        }
        let previous = self.congestion_threshold();
        self.congestion_threshold = Some(value);
        Ok(previous)
    }

    #[cfg(feature = "abi-7-13")]
    fn congestion_threshold(&self) -> u16 {
        match self.congestion_threshold {
            // Default to a threshold of 3/4 of the max background threads
            None => (self.max_background as u32 * 3 / 4) as u16,
            Some(value) => min(value, self.max_background),
        }
    }

    #[cfg(feature = "abi-7-28")]
    fn max_pages(&self) -> u16 {
        ((max(self.max_write, self.max_readahead) - 1) / page_size::get() as u32) as u16 + 1
    }
}

/// Maximum number of completion sources in each native Linux lane.
#[cfg(target_os = "linux")]
pub const MAX_COMPLETION_FDS_PER_LANE: usize = u32::BITS as usize;

/// Ready or disconnected completion sources on the native Linux session.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionReady {
    /// A liveness descriptor has disconnected. Handle before new ingress;
    /// this is not a terminal result for any particular operation.
    pub disconnected: bool,
    /// Bit `i` means read source `i` is ready or disconnected.
    pub read: u32,
    /// Bit `i` means write source `i` is ready or disconnected.
    pub write: u32,
    /// The earliest parked-work deadline has elapsed. The filesystem checks
    /// which requests expired before consuming results or making a reply.
    pub expired: bool,
}

/// Borrowed completion descriptors for parked work; guests and other carriers
/// do not poll these descriptors.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub struct CompletionSources<'a> {
    /// Only hangup/failure matters here. Do not consume packets on this
    /// subscription: another session may own their completion slots.
    pub liveness: Option<std::os::fd::BorrowedFd<'a>>,
    /// Read work completion sources, indexed by the filesystem's wake slots.
    pub read: [Option<std::os::fd::BorrowedFd<'a>>; MAX_COMPLETION_FDS_PER_LANE],
    /// Write and barrier completion sources, indexed by the filesystem's wake slots.
    pub write: [Option<std::os::fd::BorrowedFd<'a>>; MAX_COMPLETION_FDS_PER_LANE],
    /// Earliest absolute deadline of parked work, even if it has no descriptor.
    pub deadline: Option<std::time::Instant>,
    /// Pause device input for this poll if a completion descriptor or deadline
    /// is armed. The session still observes stop and transport failure. Kernel
    /// requests, including INTERRUPT and DESTROY, remain queued while paused.
    /// Use a wake that can make progress without another kernel request.
    pub pause_input: bool,
}

/// Bounded native reply tables. An undispatched WRITE also needs input
/// space on the shared owner. Control requests never consume these slots.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeQueue {
    /// A data reply.
    Read,
    /// A payload transfer plus an edit reply.
    Write,
    /// A file or directory barrier, flush or release.
    Edit,
    /// A guarded mutation that can inspect writable state before posting.
    Mutation,
}

/// Filesystem trait.
///
/// This trait must be implemented to provide a userspace filesystem via FUSE.
/// These methods correspond to fuse_lowlevel_ops in libfuse. Reasonable default
/// implementations are provided here to get a mountable filesystem that does
/// nothing.
#[allow(clippy::too_many_arguments)]
pub trait Filesystem {
    /// Temporarily hold native Linux namespace, metadata and other mutations
    /// before dispatch. The serial session can still deliver independent
    /// reads, writes, metadata observations and handle/barrier operations.
    /// Opt in only if the implementation sequences those operations against
    /// the protected publication itself. This is a nonblocking observation,
    /// not a lock or mutation grant. Rechecked before each replay; a sibling
    /// session can release the gate without owning one of our descriptors.
    /// Once the oldest guarded frame is queued, younger local WRITE/FLUSH/
    /// RELEASE dispatches can bypass it only a bounded number of times.
    /// Disjoint reads do not spend this budget. Full wire ingress can still
    /// pause every unread opcode; another carrier must not rely on this
    /// session's budget to arbitrate a shared gate.
    /// Guest transports are not scheduled by this hook.
    fn defer_mutations(&self) -> bool {
        false
    }

    /// Keep LOOKUP and GETATTR behind an outstanding namespace edit.
    /// Independent file data can still use the existing handle table.
    #[cfg(target_os = "linux")]
    fn defer_namespace_views(&self) -> bool { false }

    /// GETXATTR can be a prerequisite for the kernel's next WRITE. Only a
    /// filesystem that orders its inode observations may bypass a mutation.
    #[cfg(target_os = "linux")]
    fn defer_attribute_view(&self, _node: u64) -> bool { self.defer_mutations() }

    /// Optional, fixed native WRITE ceiling. Both Linux INIT and the
    /// bounded receive queue use it. Not used by guest dispatch.
    #[cfg(target_os = "linux")]
    /// On a mounted Linux session this also caps `max_read` and INIT readahead.
    fn native_max_write(&self) -> Option<u32> { None }

    /// Whether a native queue can accept another request on this serial
    /// session. The session may still receive other classes while full.
    #[cfg(target_os = "linux")]
    fn native_ready(&self, _queue: NativeQueue) -> bool { true }

    /// Reserve input space for WRITE or authority for a guarded edit.
    /// Refuse before consuming the frame. Only one dispatch can be live.
    #[cfg(target_os = "linux")]
    fn reserve_native(&mut self, _queue: NativeQueue) -> bool { true }

    /// Release any unused reservation, even when dispatch stopped at an
    /// ACL, protocol or admission check before the operation callback.
    #[cfg(target_os = "linux")]
    fn finish_native(&mut self, _queue: NativeQueue) {}

    /// Optional demand signal for an owner sharing resources with maintenance.
    /// The serial session sets it around request dispatch, not while waiting
    /// for the kernel or after the callback returns.
    fn request_demand(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        None
    }

    /// Return the native session's completion sources, if requests are parked.
    /// The receiver borrows the descriptors; custody stays with the filesystem.
    #[cfg(target_os = "linux")]
    fn completion_sources(&self) -> CompletionSources<'_> {
        CompletionSources::default()
    }

    /// Collect ready results and settle expired work without waiting. Update the
    /// completion sources and their deadline. No filesystem request runs between
    /// the source snapshot and this call. Readiness routes the wake, not the result:
    /// check the exact completion identity and deadline before replying, and drain
    /// or withdraw a notified source. Destroy owns any remaining teardown.
    #[cfg(target_os = "linux")]
    fn complete_ready(&mut self, _ready: CompletionReady) -> io::Result<()> {
        Err(io::Error::other("filesystem did not handle completion readiness"))
    }

    /// Handle an interrupt for this native FUSE request, without waiting.
    /// Return true if the filesystem found the original reply and owns its
    /// disposition. Reply `EINTR` if cancellation permits it. If work might
    /// already have taken effect, retain the reply for the definitive result
    /// rather than reporting a no-effect interrupt. Started work keeps its
    /// buffers and credit until terminal completion or fence.
    #[cfg(target_os = "linux")]
    fn interrupt_pending(&mut self, _unique: u64) -> bool {
        false
    }

    /// Initialize filesystem.
    /// Called before any other filesystem method.
    /// The kernel module connection can be configured using the KernelConfig object
    fn init(&mut self, _req: &Request<'_>, _config: &mut KernelConfig) -> Result<(), c_int> {
        Ok(())
    }

    /// Clean up the filesystem on exit. A failed cleanup is reported by the
    /// session even when the kernel has already unmounted the filesystem.
    fn destroy(&mut self) -> Result<(), c_int> {
        Ok(())
    }

    /// Look up a directory entry by name and get its attributes.
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        warn!("[Not Implemented] lookup(parent: {parent:#x?}, name {name:?})");
        reply.error(ENOSYS);
    }

    /// Get extended file attributes (STATX).
    ///
    /// Returns extended file attributes in a single call, combining the
    /// functionality of getattr() and readlink(). This method was added
    /// in FUSE protocol 7.40 (Linux 6.8).
    #[cfg(feature = "abi-7-30")]
    fn statx(&mut self, _req: &Request<'_>, _ino: u64, _flags: u32, _mask: u32, reply: ReplyStatx) {
        debug!("[Not Implemented] statx(ino: {_ino:#x?}, flags: {_flags:#x?}, mask: {_mask:#x?})");
        reply.error(ENOSYS);
    }

    /// Acquire or release a BSD file lock (flock).
    ///
    /// Unlike POSIX fcntl byte-range locks, BSD flock operates on entire
    /// open file descriptions and is advisory only.  The kernel translates
    /// LOCK_SH/LOCK_EX/LOCK_UN/LOCK_NB into the standard FUSE lock values
    /// with `FUSE_LK_FLOCK` set in lk_flags.
    ///
    /// Lock types: 0 (F_RDLCK/LOCK_SH), 1 (F_WRLCK/LOCK_EX), 2 (F_UNLCK).
    #[cfg(feature = "abi-7-32")]
    fn flock(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        owner: u64,
        typ: u32,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        debug!("[Not Implemented] flock(ino: {ino:#x?}, fh: {fh}, owner: {owner}, typ: {typ}, flags: {flags:#x?})");
        reply.error(ENOSYS);
    }

    /// Forget about an inode.
    /// The nlookup parameter indicates the number of lookups previously performed on
    /// this inode. If the filesystem implements inode lifetimes, it is recommended that
    /// inodes acquire a single reference on each lookup, and lose nlookup references on
    /// each forget. The filesystem may ignore forget calls, if the inodes don't need to
    /// have a limited lifetime. On unmount it is not guaranteed, that all referenced
    /// inodes will receive a forget message.
    fn forget(&mut self, _req: &Request<'_>, _ino: u64, _nlookup: u64) {}

    /// Like forget, but take multiple forget requests at once for performance. The default
    /// implementation will fallback to forget.
    #[cfg(feature = "abi-7-16")]
    fn batch_forget(&mut self, req: &Request<'_>, nodes: &[fuse_forget_one]) {
        for node in nodes {
            self.forget(req, node.nodeid, node.nlookup);
        }
    }

    /// Get file attributes.
    fn getattr(&mut self, _req: &Request<'_>, ino: u64, reply: ReplyAttr) {
        warn!("[Not Implemented] getattr(ino: {ino:#x?})");
        reply.error(ENOSYS);
    }

    /// Set file attributes.
    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        _mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        debug!(
            "[Not Implemented] setattr(ino: {ino:#x?}, mode: {mode:?}, uid: {uid:?}, \
            gid: {gid:?}, size: {size:?}, fh: {fh:?}, flags: {flags:?})"
        );
        reply.error(ENOSYS);
    }

    /// Read symbolic link.
    fn readlink(&mut self, _req: &Request<'_>, ino: u64, reply: ReplyData) {
        debug!("[Not Implemented] readlink(ino: {ino:#x?})");
        reply.error(ENOSYS);
    }

    /// Create file node.
    /// Create a regular file, character device, block device, fifo or socket node.
    fn mknod(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        reply: ReplyEntry,
    ) {
        debug!(
            "[Not Implemented] mknod(parent: {parent:#x?}, name: {name:?}, mode: {mode}, \
            umask: {umask:#x?}, rdev: {rdev})"
        );
        reply.error(ENOSYS);
    }

    /// Create a directory.
    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        reply: ReplyEntry,
    ) {
        debug!(
            "[Not Implemented] mkdir(parent: {parent:#x?}, name: {name:?}, mode: {mode}, umask: {umask:#x?})"
        );
        reply.error(ENOSYS);
    }

    /// Remove a file.
    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        debug!("[Not Implemented] unlink(parent: {parent:#x?}, name: {name:?})",);
        reply.error(ENOSYS);
    }

    /// Remove a directory.
    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        debug!("[Not Implemented] rmdir(parent: {parent:#x?}, name: {name:?})",);
        reply.error(ENOSYS);
    }

    /// Create a symbolic link.
    fn symlink(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        link_name: &OsStr,
        target: &Path,
        reply: ReplyEntry,
    ) {
        debug!(
            "[Not Implemented] symlink(parent: {parent:#x?}, link_name: {link_name:?}, target: {target:?})",
        );
        reply.error(ENOSYS);
    }

    /// Rename a file.
    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        debug!(
            "[Not Implemented] rename(parent: {parent:#x?}, name: {name:?}, newparent: {newparent:#x?}, \
            newname: {newname:?}, flags: {flags})",
        );
        reply.error(ENOSYS);
    }

    /// Create a hard link.
    fn link(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        newparent: u64,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        debug!(
            "[Not Implemented] link(ino: {ino:#x?}, newparent: {newparent:#x?}, newname: {newname:?})"
        );
        reply.error(ENOSYS);
    }

    /// Open a file.
    /// Open flags (with the exception of O_CREAT, O_EXCL, O_NOCTTY and O_TRUNC) are
    /// available in flags. Filesystem may store an arbitrary file handle (pointer, index,
    /// etc) in fh, and use this in other all other file operations (read, write, flush,
    /// release, fsync). Filesystem may also implement stateless file I/O and not store
    /// anything in fh. There are also some flags (direct_io, keep_cache) which the
    /// filesystem may set, to change the way the file is opened. See fuse_file_info
    /// structure in <fuse_common.h> for more details.
    fn open(&mut self, _req: &Request<'_>, _ino: u64, _flags: i32, reply: ReplyOpen) {
        reply.opened(0, 0);
    }

    /// Read data.
    /// Read should send exactly the number of bytes requested except on EOF or error,
    /// otherwise the rest of the data will be substituted with zeroes. An exception to
    /// this is when the file has been opened in 'direct_io' mode, in which case the
    /// return value of the read system call will reflect the return value of this
    /// operation. fh will contain the value set by the open method, or will be undefined
    /// if the open method didn't set any value.
    ///
    /// flags: these are the file flags, such as O_SYNC. Only supported with ABI >= 7.9
    /// lock_owner: only supported with ABI >= 7.9
    fn read(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        flags: i32,
        lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        warn!(
            "[Not Implemented] read(ino: {ino:#x?}, fh: {fh}, offset: {offset}, size: {size}, \
            flags: {flags:#x?}, lock_owner: {lock_owner:?})"
        );
        reply.error(ENOSYS);
    }

    /// Write data.
    /// Write should return exactly the number of bytes requested except on error. An
    /// exception to this is when the file has been opened in 'direct_io' mode, in
    /// which case the return value of the write system call will reflect the return
    /// value of this operation. fh will contain the value set by the open method, or
    /// will be undefined if the open method didn't set any value.
    ///
    /// write_flags: will contain FUSE_WRITE_CACHE, if this write is from the page cache. If set,
    /// the pid, uid, gid, and fh may not match the value that would have been sent if write cachin
    /// is disabled
    /// flags: these are the file flags, such as O_SYNC. Only supported with ABI >= 7.9
    /// lock_owner: only supported with ABI >= 7.9
    fn write(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        write_flags: u32,
        flags: i32,
        lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        debug!(
            "[Not Implemented] write(ino: {:#x?}, fh: {}, offset: {}, data.len(): {}, \
            write_flags: {:#x?}, flags: {:#x?}, lock_owner: {:?})",
            ino,
            fh,
            offset,
            data.len(),
            write_flags,
            flags,
            lock_owner
        );
        reply.error(ENOSYS);
    }

    /// Flush method.
    /// This is called on each close() of the opened file. Since file descriptors can
    /// be duplicated (dup, dup2, fork), for one open call there may be many flush
    /// calls. Filesystems shouldn't assume that flush will always be called after some
    /// writes, or that if will be called at all. fh will contain the value set by the
    /// open method, or will be undefined if the open method didn't set any value.
    /// NOTE: the name of the method is misleading, since (unlike fsync) the filesystem
    /// is not forced to flush pending writes. One reason to flush data, is if the
    /// filesystem wants to return write errors. If the filesystem supports file locking
    /// operations (setlk, getlk) it should remove all locks belonging to 'lock_owner'.
    fn flush(&mut self, _req: &Request<'_>, ino: u64, fh: u64, lock_owner: u64, reply: ReplyEmpty) {
        debug!("flush(ino: {ino:#x?}, fh: {fh}, lock_owner: {lock_owner:?})");
        reply.ok();
    }

    /// Release an open file.
    /// Release is called when there are no more references to an open file: all file
    /// descriptors are closed and all memory mappings are unmapped. For every open
    /// call there will be exactly one release call. The filesystem may reply with an
    /// error, but error values are not returned to close() or munmap() which triggered
    /// the release. fh will contain the value set by the open method, or will be undefined
    /// if the open method didn't set any value. flags will contain the same flags as for
    /// open.
    fn release(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    /// Synchronize file contents.
    /// If the datasync parameter is non-zero, then only the user data should be flushed,
    /// not the meta data.
    fn fsync(&mut self, _req: &Request<'_>, ino: u64, fh: u64, datasync: bool, reply: ReplyEmpty) {
        debug!("fsync(ino: {ino:#x?}, fh: {fh}, datasync: {datasync})");
        reply.ok();
    }

    /// Open a directory.
    /// Filesystem may store an arbitrary file handle (pointer, index, etc) in fh, and
    /// use this in other all other directory stream operations (readdir, releasedir,
    /// fsyncdir). Filesystem may also implement stateless directory I/O and not store
    /// anything in fh, though that makes it impossible to implement standard conforming
    /// directory stream operations in case the contents of the directory can change
    /// between opendir and releasedir.
    fn opendir(&mut self, _req: &Request<'_>, _ino: u64, _flags: i32, reply: ReplyOpen) {
        reply.opened(0, 0);
    }

    /// Read directory.
    /// Send a buffer filled using buffer.fill(), with size not exceeding the
    /// requested size. Send an empty buffer on end of stream. fh will contain the
    /// value set by the opendir method, or will be undefined if the opendir method
    /// didn't set any value.
    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        reply: ReplyDirectory,
    ) {
        warn!("[Not Implemented] readdir(ino: {ino:#x?}, fh: {fh}, offset: {offset})");
        reply.error(ENOSYS);
    }

    /// Read a directory with the current file status flags from this request.
    fn readdir_with_flags(
        &mut self,
        req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        _flags: i32,
        reply: ReplyDirectory,
    ) {
        self.readdir(req, ino, fh, offset, reply);
    }

    /// Read directory.
    /// Send a buffer filled using buffer.fill(), with size not exceeding the
    /// requested size. Send an empty buffer on end of stream. fh will contain the
    /// value set by the opendir method, or will be undefined if the opendir method
    /// didn't set any value.
    fn readdirplus(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        reply: ReplyDirectoryPlus,
    ) {
        debug!("[Not Implemented] readdirplus(ino: {ino:#x?}, fh: {fh}, offset: {offset})");
        reply.error(ENOSYS);
    }

    /// Read a directory with attributes and the current file status flags.
    fn readdirplus_with_flags(
        &mut self,
        req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        _flags: i32,
        reply: ReplyDirectoryPlus,
    ) {
        self.readdirplus(req, ino, fh, offset, reply);
    }

    /// Release an open directory.
    /// For every opendir call there will be exactly one releasedir call. fh will
    /// contain the value set by the opendir method, or will be undefined if the
    /// opendir method didn't set any value.
    fn releasedir(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        _fh: u64,
        _flags: i32,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    /// Synchronize directory contents.
    /// If the datasync parameter is set, then only the directory contents should
    /// be flushed, not the meta data. fh will contain the value set by the opendir
    /// method, or will be undefined if the opendir method didn't set any value.
    fn fsyncdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        debug!("fsyncdir(ino: {ino:#x?}, fh: {fh}, datasync: {datasync})");
        reply.ok();
    }

    /// Get file system statistics.
    fn statfs(&mut self, _req: &Request<'_>, _ino: u64, reply: ReplyStatfs) {
        reply.statfs(0, 0, 0, 0, 0, 512, 255, 0);
    }

    /// Flush all dirty data and metadata to stable storage (syncfs).
    ///
    /// This is a filesystem-wide durability barrier, unlike per-file
    /// fsync.  Corresponds to the Linux syncfs(2) system call.
    /// Added in FUSE protocol 7.39 (Linux 6.8).
    #[cfg(feature = "abi-7-31")]
    fn syncfs(&mut self, _req: &Request<'_>, reply: ReplyEmpty) {
        reply.ok();
    }

    /// Set an extended attribute.
    fn setxattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        name: &OsStr,
        _value: &[u8],
        flags: i32,
        position: u32,
        reply: ReplyEmpty,
    ) {
        debug!(
            "[Not Implemented] setxattr(ino: {ino:#x?}, name: {name:?}, flags: {flags:#x?}, position: {position})"
        );
        reply.error(ENOSYS);
    }

    /// Get an extended attribute.
    /// If `size` is 0, the size of the value should be sent with `reply.size()`.
    /// If `size` is not 0, and the value fits, send it with `reply.data()`, or
    /// `reply.error(ERANGE)` if it doesn't.
    fn getxattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        name: &OsStr,
        size: u32,
        reply: ReplyXattr,
    ) {
        debug!("[Not Implemented] getxattr(ino: {ino:#x?}, name: {name:?}, size: {size})");
        reply.error(ENOSYS);
    }

    /// List extended attribute names.
    /// If `size` is 0, the size of the value should be sent with `reply.size()`.
    /// If `size` is not 0, and the value fits, send it with `reply.data()`, or
    /// `reply.error(ERANGE)` if it doesn't.
    fn listxattr(&mut self, _req: &Request<'_>, ino: u64, size: u32, reply: ReplyXattr) {
        debug!("[Not Implemented] listxattr(ino: {ino:#x?}, size: {size})");
        reply.error(ENOSYS);
    }

    /// Remove an extended attribute.
    fn removexattr(&mut self, _req: &Request<'_>, ino: u64, name: &OsStr, reply: ReplyEmpty) {
        debug!("[Not Implemented] removexattr(ino: {ino:#x?}, name: {name:?})");
        reply.error(ENOSYS);
    }

    /// Check file access permissions.
    /// This will be called for the access() system call. If the 'default_permissions'
    /// mount option is given, this method is not called. This method is not called
    /// under Linux kernel versions 2.4.x
    fn access(&mut self, _req: &Request<'_>, ino: u64, mask: i32, reply: ReplyEmpty) {
        debug!("[Not Implemented] access(ino: {ino:#x?}, mask: {mask})");
        reply.error(ENOSYS);
    }

    /// Create and open a file.
    /// If the file does not exist, first create it with the specified mode, and then
    /// open it. Open flags (with the exception of O_NOCTTY) are available in flags.
    /// Filesystem may store an arbitrary file handle (pointer, index, etc) in fh,
    /// and use this in other all other file operations (read, write, flush, release,
    /// fsync). There are also some flags (direct_io, keep_cache) which the
    /// filesystem may set, to change the way the file is opened. See fuse_file_info
    /// structure in <fuse_common.h> for more details. If this method is not
    /// implemented or under Linux kernel versions earlier than 2.6.15, the mknod()
    /// and open() methods will be called instead.
    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        debug!(
            "[Not Implemented] create(parent: {parent:#x?}, name: {name:?}, mode: {mode}, umask: {umask:#x?}, \
            flags: {flags:#x?})"
        );
        reply.error(ENOSYS);
    }

    /// Create and open an unnamed regular file in `parent`.
    #[cfg(feature = "linux-tmpfile")]
    fn tmpfile(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        debug!(
            "[Not Implemented] tmpfile(parent: {parent:#x?}, mode: {mode}, umask: {umask:#x?}, \
            flags: {flags:#x?})"
        );
        reply.error(ENOSYS);
    }

    /// Test for a POSIX file lock.
    fn getlk(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        lock_owner: u64,
        start: u64,
        end: u64,
        typ: i32,
        pid: u32,
        reply: ReplyLock,
    ) {
        debug!(
            "[Not Implemented] getlk(ino: {ino:#x?}, fh: {fh}, lock_owner: {lock_owner}, start: {start}, \
            end: {end}, typ: {typ}, pid: {pid})"
        );
        reply.error(ENOSYS);
    }

    /// Acquire, modify or release a POSIX file lock.
    /// For POSIX threads (NPTL) there's a 1-1 relation between pid and owner, but
    /// otherwise this is not always the case.  For checking lock ownership,
    /// 'fi->owner' must be used. The l_pid field in 'struct flock' should only be
    /// used to fill in this field in getlk(). Note: if the locking methods are not
    /// implemented, the kernel will still allow file locking to work locally.
    /// Hence these are only interesting for network filesystems and similar.
    fn setlk(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        lock_owner: u64,
        start: u64,
        end: u64,
        typ: i32,
        lk_flags: u32,
        pid: u32,
        sleep: bool,
        reply: ReplyEmpty,
    ) {
        debug!(
            "[Not Implemented] setlk(ino: {ino:#x?}, fh: {fh}, lock_owner: {lock_owner}, start: {start}, \\
            end: {end}, typ: {typ}, lk_flags: {lk_flags:#x}, pid: {pid}, sleep: {sleep})"
        );
        reply.error(ENOSYS);
    }

    /// Map block index within file to block index within device.
    /// Note: This makes sense only for block device backed filesystems mounted
    /// with the 'blkdev' option
    fn bmap(&mut self, _req: &Request<'_>, ino: u64, blocksize: u32, idx: u64, reply: ReplyBmap) {
        debug!("[Not Implemented] bmap(ino: {ino:#x?}, blocksize: {blocksize}, idx: {idx})",);
        reply.error(ENOSYS);
    }

    /// control device
    fn ioctl(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        flags: u32,
        cmd: u32,
        in_data: &[u8],
        out_size: u32,
        reply: ReplyIoctl,
    ) {
        debug!(
            "[Not Implemented] ioctl(ino: {:#x?}, fh: {}, flags: {}, cmd: {}, \
            in_data.len(): {}, out_size: {})",
            ino,
            fh,
            flags,
            cmd,
            in_data.len(),
            out_size,
        );
        reply.error(ENOSYS);
    }

    /// Poll for events
    #[cfg(feature = "abi-7-11")]
    fn poll(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        kh: u64,
        events: u32,
        flags: u32,
        reply: ReplyPoll,
    ) {
        debug!("[Not Implemented] poll(ino: {ino:#x?}, fh: {fh}, kh: {kh}, events: {events}, flags: {flags})");
        reply.error(ENOSYS);
    }

    /// Preallocate or deallocate space to a file
    fn fallocate(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        length: i64,
        mode: i32,
        reply: ReplyEmpty,
    ) {
        debug!(
            "[Not Implemented] fallocate(ino: {ino:#x?}, fh: {fh}, offset: {offset}, \
            length: {length}, mode: {mode})"
        );
        reply.error(ENOSYS);
    }

    /// Reposition read/write file offset
    fn lseek(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        fh: u64,
        offset: i64,
        whence: i32,
        reply: ReplyLseek,
    ) {
        debug!(
            "[Not Implemented] lseek(ino: {ino:#x?}, fh: {fh}, offset: {offset}, whence: {whence})"
        );
        reply.error(ENOSYS);
    }

    /// Copy the specified range from the source inode to the destination inode
    fn copy_file_range(
        &mut self,
        _req: &Request<'_>,
        ino_in: u64,
        fh_in: u64,
        offset_in: i64,
        ino_out: u64,
        fh_out: u64,
        offset_out: i64,
        len: u64,
        flags: u32,
        reply: ReplyWrite,
    ) {
        debug!(
            "[Not Implemented] copy_file_range(ino_in: {ino_in:#x?}, fh_in: {fh_in}, \
            offset_in: {offset_in}, ino_out: {ino_out:#x?}, fh_out: {fh_out}, offset_out: {offset_out}, \
            len: {len}, flags: {flags})"
        );
        reply.error(ENOSYS);
    }

    /// macOS only: Rename the volume. Set fuse_init_out.flags during init to
    /// FUSE_VOL_RENAME to enable
    #[cfg(target_os = "macos")]
    fn setvolname(&mut self, _req: &Request<'_>, name: &OsStr, reply: ReplyEmpty) {
        debug!("[Not Implemented] setvolname(name: {:?})", name);
        reply.error(ENOSYS);
    }

    /// Linux 6.13+ and macOS: atomically exchange two files
    fn exchange(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        options: u64,
        reply: ReplyEmpty,
    ) {
        debug!(
            "[Not Implemented] exchange(parent: {parent:#x?}, name: {name:?}, newparent: {newparent:#x?}, \
            newname: {newname:?}, options: {options})"
        );
        reply.error(ENOSYS);
    }

    /// macOS only: Query extended times (bkuptime and crtime). Set fuse_init_out.flags
    /// during init to FUSE_XTIMES to enable
    #[cfg(target_os = "macos")]
    fn getxtimes(&mut self, _req: &Request<'_>, ino: u64, reply: ReplyXTimes) {
        debug!("[Not Implemented] getxtimes(ino: {:#x?})", ino);
        reply.error(ENOSYS);
    }
}

/// Mount the given filesystem to the given mountpoint. This function will
/// not return until the filesystem is unmounted.
///
/// Synchronously mount the filesystem. Blocks until unmounted.
pub fn mount2<FS: Filesystem, P: AsRef<Path>>(
    filesystem: FS,
    mountpoint: P,
    options: &[MountOption],
) -> io::Result<()> {
    check_option_conflicts(options)?;
    Session::new(filesystem, mountpoint.as_ref(), options).and_then(|mut se| se.run())
}

/// Mount the given filesystem to the given mountpoint. This function spawns
/// a background thread to handle filesystem operations while being mounted
/// and therefore returns immediately. The returned handle should be stored
/// to reference the mounted filesystem. If it's dropped, the filesystem will
/// be unmounted.
///
/// NOTE: This is the corresponding function to mount2.
pub fn spawn_mount2<'a, FS: Filesystem + Send + 'static + 'a, P: AsRef<Path>>(
    filesystem: FS,
    mountpoint: P,
    options: &[MountOption],
) -> io::Result<BackgroundSession> {
    check_option_conflicts(options)?;
    Session::new(filesystem, mountpoint.as_ref(), options).and_then(|se| se.spawn())
}
