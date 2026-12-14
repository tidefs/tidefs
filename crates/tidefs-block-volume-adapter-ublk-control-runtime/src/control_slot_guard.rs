// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Keep live carriers out of the operator's numeric slot cleanup.
use super::{
    add_dev_info_for, device_slot, issue_del_dev, issue_get_dev_info2, submit_add_dev, submit_del_dev,
    UblkControlAddDevError, UblkControlAddDevInput, UblkControlAddDevOutcome, UblkControlDelDevInput,
};
use std::{
    fs::{self, File},
    io,
    path::Path,
    time::{Duration, Instant},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::FileTypeExt,
    },
};
use tidefs_ublk_abi::UblkDeviceState;

// Linux preserves this userspace-owned field in the slot even when the owner
// dies. It is not a feature bit, PID, readiness proof, or grant identifier.
const LOCAL: u64 = u64::from_le_bytes(*b"TFSLOCAL");
// Keep the existing FUSE tag: canonical fresh exports now use the same guard.
const FRESH_OWNED: u64 = u64::from_le_bytes(*b"TFSFMNT1");
const SLOT_CLASS: &str = "/sys/class/ublk-char";
const DELEGATED: u64 = u64::from_le_bytes(*b"TFSDELEG");

fn lock(control: &File, kind: libc::c_int) -> io::Result<()> {
    if !control.metadata()?.file_type().is_char_device() {
        return Err(io::Error::other("ublk control is not a character device"));
    }
    try_lock(control, kind)
}

fn try_lock(file: &File, kind: libc::c_int) -> io::Result<()> {
    // SAFETY: the live file supplies the fd. flock takes no pointers.
    if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(io::Error::new(
                error.kind(),
                "ublk slot allocation or numeric detach is in progress",
            ));
        }
        return Err(error);
    }
    Ok(())
}

/// Allocate a freshly tagged slot, using a fresh open of the host's canonical
/// control node. The open description (including the lock) is not retained by
/// the carrier after allocation. All numeric detach callers must share its
/// control inode; this does not fence direct kernel commands by a privileged user.
///
/// # Errors
/// Refuses a contended lock, failed allocation, or a reply without the tag.
pub fn allocate_delegated(
    control: File,
    input: UblkControlAddDevInput,
) -> io::Result<UblkControlAddDevOutcome> {
    allocate_tagged(control, input, DELEGATED).map_err(FreshSlotAllocationError::into_io_error)
}

/// Tag an ordinary serving slot before setup can start or expose its disk.
/// The serving owner, not the numeric cleanup command, tears it down.
///
/// # Errors
/// Refuses a contended lock, failed allocation, or a reply without the tag.
pub fn allocate_local(
    control: File,
    input: UblkControlAddDevInput,
) -> io::Result<UblkControlAddDevOutcome> {
    allocate_tagged(control, input, LOCAL).map_err(FreshSlotAllocationError::into_io_error)
}

/// The kernel holds this identity from ADD_DEV until slot retirement. The
/// caller records it before acquiring Pool custody and uses it only once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingUblkSlot(u64);

impl PendingUblkSlot {
    /// Reject zero and the fixed tags used by other carriers.
    pub fn from_token(token: u64) -> io::Result<Self> {
        if matches!(token, 0 | LOCAL | FRESH_OWNED | DELEGATED) {
            return Err(io::Error::other("invalid standalone ublk allocation token"));
        }
        Ok(Self(token))
    }

    /// Allocate with the previously recorded startup token, not a numeric ID.
    /// Distinguish a refusal before ADD (or confirmed slot removal) from an
    /// attempt that may have left a slot behind.
    pub fn allocate(
        self,
        control: File,
        input: UblkControlAddDevInput,
    ) -> Result<UblkControlAddDevOutcome, FreshSlotAllocationError> {
        allocate_tagged(control, input, self.0)
    }

    /// Retire the exact predecessor's unpublished slot, if it reached ADD.
    /// The caller holds Pool startup exclusion and has proved the claimant
    /// dead. A published disk must use normal disk-incarnation recovery.
    pub fn retire(self) -> io::Result<()> {
        let control = super::UblkControlRuntime::new()?;
        let control = &control.control_file;
        lock(control, libc::LOCK_EX)?;
        let mut matched = None;
        for entry in fs::read_dir(SLOT_CLASS)? {
            let entry = entry?;
            let Some(id) = slot_id(&entry.file_name()) else {
                continue;
            };
            match issue_get_dev_info2(control.as_fd(), id) {
                Ok(info) if info.ublksrv_flags == self.0 => {
                    if matched.replace(id).is_some() {
                        return Err(io::Error::other(
                            "multiple ublk slots have the pending allocation token",
                        ));
                    }
                }
                Ok(_) | Err(super::UblkControlGetDevInfo2Error::UblkCommandErrno(libc::ENODEV)) => {
                    ()
                }
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "classify ublk slot {id}: {error:?}"
                    )))
                }
            }
        }
        if let Some(id) = matched {
            retire_asynchronously(control, id).map_err(|error| {
                io::Error::other(format!("retire pending ublk slot {id}: {error:?}"))
            })?;
        }
        Ok(())
    }
}

/// Result of a failed attempt to acquire a tagged ublk slot.
#[derive(Debug)]
pub enum FreshSlotAllocationError {
    /// No ADD could have reached Linux, or the exact unstarted slot was removed.
    Refused(io::Error),
    /// The caller cannot prove absence of a slot left by this attempt.
    Uncertain(io::Error),
}

impl FreshSlotAllocationError {
    fn add(error: UblkControlAddDevError) -> Self {
        use UblkControlAddDevError::*;
        let before_submission = matches!(error,
            UnsupportedCommand(_) | ZeroHardwareQueues | TooManyHardwareQueues |
            ZeroQueueDepth | QueueDepthTooLarge | ZeroMaxIoBufferBytes |
            MissingRequiredFeatureFlag(_) | IoUringSetupErrno(_) |
            IoUringSetupMissingErrno | SubmissionQueueFull);
        let error = io::Error::other(format!("ublk ADD_DEV failed: {error:?}"));
        if before_submission { Self::Refused(error) } else { Self::Uncertain(error) }
    }

    fn after_add(error: io::Error, cleanup: Result<super::UblkControlDelDevOutcome, super::UblkControlDelDevError>) -> Self {
        let message = io::Error::other(format!("{error}; unstarted slot cleanup: {cleanup:?}"));
        if cleanup.is_ok() { Self::Refused(message) } else { Self::Uncertain(message) }
    }

    fn into_io_error(self) -> io::Error {
        match self { Self::Refused(error) | Self::Uncertain(error) => error }
    }
}

/// A fresh owned slot, locked from allocation through serving and teardown.
pub struct FreshOwnedSlot {
    id: u32,
    _pin: File,
}

impl FreshOwnedSlot {
    /// Retire the dead disk without waiting for its old block references.
    /// Allow a bounded wait for the exact live slot's kernel release work.
    /// Acceptance does not certify destruction or a clean shutdown.
    ///
    /// # Errors
    /// Refuses a slot not proven dead or a failed kernel retirement command.
    pub fn retire_dead(&self, control: &File, wait_for_release: Duration) -> io::Result<()> {
        let started = Instant::now();
        loop {
            let info = issue_get_dev_info2(control.as_fd(), self.id)
                .map_err(|error| io::Error::other(format!("classify fresh ublk slot {}: {error:?}", self.id)))?;
            if is_dead_fresh_slot(self.id, &info) {
                return retire_asynchronously(control, self.id)
                    .map_err(|error| io::Error::other(format!("retire fresh ublk slot {}: {error:?}", self.id)));
            }
            let remaining = wait_for_release.saturating_sub(started.elapsed());
            if remaining.is_zero() || !is_exact_fresh_slot(self.id, &info)
                || UblkDeviceState::from_raw(info.state) != UblkDeviceState::Live
            {
                return Err(io::Error::other(format!("fresh ublk slot {} not proven dead", self.id)));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

/// Reclaim dead fresh-only FUSE and canonical slots, then allocate a new slot.
/// Keep the returned sysfs directory locked until the carrier finishes cleanup.
///
/// # Errors
/// Refuses a contended control lock, failed allocation, or a new slot whose
/// sysfs directory could not be pinned and locked. Distinguishes confirmed
/// refusal from an allocation with an unproved outcome.
pub fn allocate_fresh_owned(
    control: File,
    input: UblkControlAddDevInput,
) -> Result<(UblkControlAddDevOutcome, FreshOwnedSlot), FreshSlotAllocationError> {
    // Cooperating allocators and numeric detach cannot replace a slot between
    // GET_DEV_INFO2 and DEL_DEV_ASYNC. Never take a blocking slot lock here.
    lock(&control, libc::LOCK_EX).map_err(FreshSlotAllocationError::Refused)?;
    retire_dead_fresh_owned(&control).map_err(FreshSlotAllocationError::Refused)?;
    let result = add_tagged(&control, input, FRESH_OWNED)?;
    let id = result.dev_info.dev_id;
    match lock_slot(&Path::new(SLOT_CLASS).join(format!("ublkc{id}"))) {
        Ok(pin) => Ok((result, FreshOwnedSlot { id, _pin: pin })),
        Err(error) => {
            let cleanup = issue_del_dev(control.as_fd(), UblkControlDelDevInput { dev_id: id });
            Err(FreshSlotAllocationError::after_add(io::Error::other(format!("pin new ublk slot {id}: {error}")), cleanup))
        }
    }
}

fn lock_slot(path: &Path) -> io::Result<File> {
    // Open the target directory (the class entry itself can be a symlink).
    // Holding this file pins the identity of the kernfs inode, not the disk.
    let slot = File::open(path)?;
    if !slot.metadata()?.is_dir() {
        return Err(io::Error::other("ublk sysfs slot is not a directory"));
    }
    try_lock(&slot, libc::LOCK_EX)?;
    Ok(slot)
}

fn retire_dead_fresh_owned(control: &File) -> io::Result<()> {
    for entry in fs::read_dir(SLOT_CLASS)? {
        let entry = entry?;
        let Some(id) = slot_id(&entry.file_name()) else { continue };
        let Ok(_slot) = lock_slot(&entry.path()) else {
            continue;
        };
        let Ok(info) = issue_get_dev_info2(control.as_fd(), id) else {
            continue;
        };
        if !is_dead_fresh_slot(id, &info) {
            continue;
        }
        // The last block reference may outlive the dead disk's serving owner.
        if let Err(error) = retire_asynchronously(control, id) {
            eprintln!("tidefs ublk: cannot retire dead fresh export slot {id}: {error:?}");
        }
    }
    Ok(())
}

fn is_dead_fresh_slot(id: u32, info: &tidefs_ublk_abi::UblkSrvCtrlDevInfo) -> bool {
    is_exact_fresh_slot(id, info) && UblkDeviceState::from_raw(info.state) == UblkDeviceState::Dead
}

fn is_exact_fresh_slot(id: u32, info: &tidefs_ublk_abi::UblkSrvCtrlDevInfo) -> bool {
    info.dev_id == id && info.ublksrv_flags == FRESH_OWNED
}

fn slot_id(name: &std::ffi::OsStr) -> Option<u32> {
    name.to_str()?.strip_prefix("ublkc")?.parse().ok()
}

fn retire_asynchronously(control: &File, id: u32) -> Result<(), super::UblkControlDelDevError> {
    let request = tidefs_ublk_abi::ioctl_read(
        tidefs_ublk_abi::UBLK_CMD_DEL_DEV_ASYNC,
        size_of::<tidefs_ublk_abi::UblkSrvCtrlCmd>(),
    );
    match submit_del_dev(
        control.as_fd(),
        UblkControlDelDevInput { dev_id: id },
        request.raw(),
    ) {
        Ok(_) | Err(super::UblkControlDelDevError::UblkCommandErrno(libc::ENODEV)) => Ok(()),
        Err(error) => Err(error),
    }
}

fn allocate_tagged(
    control: File,
    input: UblkControlAddDevInput,
    tag: u64,
) -> Result<UblkControlAddDevOutcome, FreshSlotAllocationError> {
    lock(&control, libc::LOCK_SH).map_err(FreshSlotAllocationError::Refused)?;
    add_tagged(&control, input, tag)
}

fn add_tagged(
    control: &File,
    input: UblkControlAddDevInput,
    tag: u64,
) -> Result<UblkControlAddDevOutcome, FreshSlotAllocationError> {
    let mut info = add_dev_info_for(input, device_slot::ANY_FREE)
        .map_err(|e| FreshSlotAllocationError::Refused(io::Error::other(format!("ublk ADD_DEV input: {e:?}"))))?;
    info.ublksrv_flags = tag;
    let fd = control.as_fd();
    let result = submit_add_dev(fd, input, info)
        .map_err(FreshSlotAllocationError::add)?;
    if result.dev_info.ublksrv_flags != tag {
        // A successful ADD returned this exact ID; no queue has opened it.
        let cleanup = issue_del_dev(
            fd,
            UblkControlDelDevInput {
                dev_id: result.dev_info.dev_id,
            },
        );
        return Err(FreshSlotAllocationError::after_add(
            io::Error::other("ublk ADD_DEV did not retain the slot tag"), cleanup,
        ));
    }
    Ok(result)
}

/// Remove only a dead untagged slot. Hold the exclusive control lock from
/// classification through deletion. A TideFS serving slot starts with its tag;
/// old live or recoverable slots are refused even without a tag. This does not
/// serialize raw kernel commands or legacy untagged startup.
///
/// # Errors
/// Refuses a contended lock, unreadable or ineligible slot, or failed delete.
pub fn remove_unowned(control: File, dev_id: u32) -> io::Result<()> {
    lock(&control, libc::LOCK_EX)?;
    let fd = control.as_fd();
    let info = issue_get_dev_info2(fd, dev_id).map_err(|e| {
        io::Error::other(format!(
            "cannot classify ublk device {dev_id}: GET_DEV_INFO2 failed: {e:?}"
        ))
    })?;
    if info.ublksrv_flags == DELEGATED {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            format!("ublk device {dev_id} is delegated; stop its attach owner and wait for quorum return")));
    }
    if info.ublksrv_flags != 0 || UblkDeviceState::from_raw(info.state) != UblkDeviceState::Dead {
        return Err(io::Error::other(format!(
            "ublk device {dev_id} is busy or retained for recovery; close it through its attach owner"
        )));
    }
    issue_del_dev(fd, UblkControlDelDevInput { dev_id })
        .map_err(|e| io::Error::other(format!("UBLK_CMD_DEL_DEV failed: {e:?}")))?;
    Ok(())
}
