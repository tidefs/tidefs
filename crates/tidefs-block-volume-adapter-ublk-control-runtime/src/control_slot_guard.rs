// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Keep live carriers out of the operator's numeric slot cleanup.
use super::{
    add_dev_info_for, device_slot, issue_del_dev, issue_get_dev_info2, submit_add_dev,
    UblkControlAddDevInput, UblkControlAddDevOutcome, UblkControlDelDevInput,
};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::FileTypeExt,
    },
};
use tidefs_ublk_abi::UblkDeviceState;

// Linux preserves this userspace-owned field in the slot even when the owner
// dies. It is not a feature bit, PID, readiness proof, or grant identifier.
const LOCAL: u64 = u64::from_le_bytes(*b"TFSLOCAL");
const DELEGATED: u64 = u64::from_le_bytes(*b"TFSDELEG");

fn lock(control: &File, kind: libc::c_int) -> io::Result<()> {
    if !control.metadata()?.file_type().is_char_device() {
        return Err(io::Error::other("ublk control is not a character device"));
    }
    // SAFETY: the live file supplies the fd. flock takes no pointers.
    if unsafe { libc::flock(control.as_raw_fd(), kind | libc::LOCK_NB) } != 0 {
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
    allocate_tagged(control, input, DELEGATED)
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
    allocate_tagged(control, input, LOCAL)
}

fn allocate_tagged(
    control: File,
    input: UblkControlAddDevInput,
    tag: u64,
) -> io::Result<UblkControlAddDevOutcome> {
    lock(&control, libc::LOCK_SH)?;
    let mut info = add_dev_info_for(input, device_slot::ANY_FREE)
        .map_err(|e| io::Error::other(format!("ublk ADD_DEV input: {e:?}")))?;
    info.ublksrv_flags = tag;
    let fd = control.as_fd();
    let result = submit_add_dev(fd, input, info)
        .map_err(|e| io::Error::other(format!("ublk ADD_DEV failed: {e:?}")))?;
    if result.dev_info.ublksrv_flags != tag {
        // A successful ADD returned this exact ID; no queue has opened it.
        let cleanup = issue_del_dev(
            fd,
            UblkControlDelDevInput {
                dev_id: result.dev_info.dev_id,
            },
        );
        return Err(io::Error::other(format!(
            "ublk ADD_DEV did not retain the slot tag; unstarted slot cleanup: {cleanup:?}"
        )));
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
