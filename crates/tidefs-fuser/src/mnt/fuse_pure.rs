//! Native FFI bindings to libfuse.
//!
//! This is a small set of bindings that are required to mount/unmount FUSE filesystems and
//! open/close a fd to the FUSE kernel driver.

#![warn(missing_debug_implementations)]
#![allow(missing_docs)]

#[cfg(not(feature = "libfuse"))]
use super::is_mounted;
use super::mount_options::{
    atime_remount_flags, is_fusermount_mount_option, option_group, option_to_flag,
    option_to_string, MountOption, MountOptionGroup,
};
use log::{debug, error};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io;
use std::io::{Error, ErrorKind, IoSliceMut, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::{mem, mem::MaybeUninit, ptr};

const FUSERMOUNT_BIN: &str = "fusermount";
const FUSERMOUNT3_BIN: &str = "fusermount3";
const FUSERMOUNT_COMM_ENV: &str = "_FUSE_COMMFD";

#[cfg(not(feature = "libfuse"))]
#[derive(Debug)]
pub struct Mount {
    mountpoint: CString,
    auto_unmount_socket: Option<UnixStream>,
    fuse_device: Arc<File>,
}
#[cfg(not(feature = "libfuse"))]
impl Mount {
    pub fn new(mountpoint: &Path, options: &[MountOption]) -> io::Result<(Arc<File>, Mount)> {
        let mountpoint = mountpoint.canonicalize()?;
        let (file, sock) = fuse_mount_pure(mountpoint.as_os_str(), options)?;
        let file = Arc::new(file);
        Ok((
            file.clone(),
            Mount {
                mountpoint: CString::new(mountpoint.as_os_str().as_bytes())?,
                auto_unmount_socket: sock,
                fuse_device: file,
            },
        ))
    }
}

#[cfg(not(feature = "libfuse"))]
impl Drop for Mount {
    fn drop(&mut self) {
        use std::io::ErrorKind::PermissionDenied;
        if !is_mounted(&self.fuse_device) {
            // If the filesystem has already been unmounted, avoid unmounting it again.
            // Unmounting it a second time could cause a race with a newly mounted filesystem
            // living at the same mountpoint
            return;
        }
        if let Some(sock) = mem::take(&mut self.auto_unmount_socket) {
            drop(sock);
            // fusermount in auto-unmount mode, no more work to do.
            return;
        }
        if let Err(err) = super::libc_umount(&self.mountpoint) {
            if err.kind() == PermissionDenied {
                // Linux always returns EPERM for non-root users.  We have to let the
                // library go through the setuid-root "fusermount -u" to unmount.
                fuse_unmount_pure(&self.mountpoint)
            } else {
                tidefs_diagnostic_output::message(format_args!(
                    "FUSE direct unmount failed for {:?}: {err}",
                    self.mountpoint
                ));
            }
        }
    }
}

/// Attach without creating a pathname unmount owner, even when the ordinary
/// session uses libfuse. Both the direct mount and helper receive the same
/// options; neither may arm auto-unmount or require pathname rollback.
pub(crate) fn mount_for_operator(path: &Path, options: &[MountOption]) -> io::Result<Arc<File>> {
    // The helper parses a comma-separated option list. Do not allow raw
    // options or names that can introduce an option of their own.
    let explicit_only = options.iter().all(|option| match option {
        MountOption::AutoUnmount | MountOption::CUSTOM(_) => false,
        MountOption::FSName(name) | MountOption::Subtype(name) => !name.contains([',', '\\']),
        _ => true,
    });
    if !explicit_only || atime_remount_flags(options).is_some() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "operator-owned FUSE mount requires options that take effect at attachment",
        ));
    }
    let (file, socket) = fuse_mount_pure(path.canonicalize()?.as_os_str(), options)?;
    debug_assert!(socket.is_none());
    Ok(Arc::new(file))
}

fn fuse_mount_pure(
    mountpoint: &OsStr,
    options: &[MountOption],
) -> Result<(File, Option<UnixStream>), io::Error> {
    if options.contains(&MountOption::AutoUnmount) {
        // Auto unmount is only supported via fusermount
        return fuse_mount_fusermount(mountpoint, options);
    }

    let res = fuse_mount_sys(mountpoint, options)?;
    if let Some(file) = res {
        Ok((file, None))
    } else {
        // Retry
        fuse_mount_fusermount(mountpoint, options)
    }
}

// SAFETY: mountpoint is a valid null-terminated CStr; MNT_DETACH is
// a valid flag for umount2(2) with no other safety preconditions.
fn fuse_unmount_pure(mountpoint: &CStr) {
    #[cfg(target_os = "linux")]
    unsafe {
        // SAFETY: mountpoint is a valid null-terminated CStr; MNT_DETACH
        // is a valid umount2 flag. The call has no memory safety
        // preconditions beyond the pointer validity already satisfied.
        let result = libc::umount2(mountpoint.as_ptr(), libc::MNT_DETACH);
        if result == 0 {
            return;
        }
    }
    #[cfg(target_os = "macos")]
    unsafe {
        // SAFETY: mountpoint is a valid null-terminated CStr; MNT_FORCE
        // is a valid unmount flag. No additional safety preconditions.
        let result = libc::unmount(mountpoint.as_ptr(), libc::MNT_FORCE);
        if result == 0 {
            return;
        }
    }

    let helper = detect_fusermount_bin();
    let mut builder = Command::new(&helper);
    builder.stdout(Stdio::piped()).stderr(Stdio::piped());
    builder
        .arg("-u")
        .arg("-q")
        .arg("-z")
        .arg("--")
        .arg(OsStr::from_bytes(mountpoint.to_bytes()));

    match builder.output() {
        Ok(output) => {
            if !output.status.success() {
                tidefs_diagnostic_output::message(format_args!(
                    "FUSE unmount helper failed for {mountpoint:?}: {helper}: {}",
                    output.status
                ));
            }
            debug!("fusermount: {}", String::from_utf8_lossy(&output.stdout));
            debug!("fusermount: {}", String::from_utf8_lossy(&output.stderr));
        }
        Err(error) => tidefs_diagnostic_output::message(format_args!(
            "FUSE unmount helper failed for {mountpoint:?}: {helper}: {error}"
        )),
    }
}

fn detect_fusermount_bin() -> String {
    for name in [
        FUSERMOUNT3_BIN.to_string(),
        FUSERMOUNT_BIN.to_string(),
        format!("/bin/{FUSERMOUNT3_BIN}"),
        format!("/bin/{FUSERMOUNT_BIN}"),
    ]
    .iter()
    {
        if Command::new(name).arg("-h").output().is_ok() {
            return name.to_string();
        }
    }
    // Default to fusermount3
    FUSERMOUNT3_BIN.to_string()
}

fn receive_fusermount_message(socket: &UnixStream) -> Result<File, Error> {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};

    let mut byte = [0];
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut control);
    let reply = loop {
        match recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut byte)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            result => break result?,
        }
    };
    if reply.bytes == 0 {
        return Err(Error::new(
            ErrorKind::UnexpectedEof,
            "fusermount closed its socket without sending a device descriptor",
        ));
    }
    if reply
        .flags
        .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "truncated fusermount reply",
        ));
    }
    // Received descriptors are owned, including the unread ones on error.
    let invalid = || {
        Error::new(
            ErrorKind::InvalidData,
            "expected one device descriptor from fusermount",
        )
    };
    let mut messages = ancillary.drain();
    let fd = match messages.next() {
        Some(RecvAncillaryMessage::ScmRights(mut fds)) if fds.len() == 1 => {
            fds.next().ok_or_else(invalid)?
        }
        _ => return Err(invalid()),
    };
    if messages.next().is_some() {
        return Err(invalid());
    }
    Ok(File::from(fd))
}

fn with_fusermount_socket(mut command: Command, socket: UnixStream) -> Command {
    command.env(FUSERMOUNT_COMM_ENV, socket.as_raw_fd().to_string());
    // SAFETY: the command holds the socket open; the callback uses only
    // async-signal-safe fcntl and captures errno without allocating.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                return Err(Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

fn fuse_mount_fusermount(
    mountpoint: &OsStr,
    options: &[MountOption],
) -> Result<(File, Option<UnixStream>), Error> {
    let (child_socket, receive_socket) = UnixStream::pair()?;

    let mut builder = Command::new(detect_fusermount_bin());
    builder.stdout(Stdio::piped()).stderr(Stdio::piped());
    let driver_options: Vec<String> = options
        .iter()
        .filter(|option| is_fusermount_mount_option(option))
        .map(option_to_string)
        .collect();
    if !driver_options.is_empty() {
        builder.arg("-o");
        builder.arg(driver_options.join(","));
    }
    builder.arg("--").arg(mountpoint);
    // The temporary command closes the parent's copy when spawn returns.
    let fusermount_child = with_fusermount_socket(builder, child_socket).spawn()?;

    let file = match receive_fusermount_message(&receive_socket) {
        Ok(f) => f,
        Err(receive_error) => {
            // Close our socket before collecting the helper's error output.
            drop(receive_socket);
            let output = match fusermount_child.wait_with_output() {
                Ok(output) => output,
                Err(e) => {
                    return Err(Error::new(
                        ErrorKind::Other,
                        format!("{receive_error}; could not collect fusermount result: {e}"),
                    ))
                }
            };
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim_end();
            let kind = if stderr.contains("only allowed if 'user_allow_other' is set") {
                ErrorKind::PermissionDenied
            } else {
                receive_error.kind()
            };
            let detail = format!("{receive_error}; fusermount {}", output.status);
            return Err(Error::new(
                kind,
                if stderr.is_empty() {
                    detail
                } else {
                    format!("{detail}: {stderr}")
                },
            ));
        }
    };
    let mut receive_socket = Some(receive_socket);

    if let Err(err) = apply_fuse_atime_remount(mountpoint, options) {
        drop(file);
        drop(mem::take(&mut receive_socket));
        if let Ok(c_mountpoint) = CString::new(mountpoint.as_bytes()) {
            fuse_unmount_pure(&c_mountpoint);
        }
        if !options.contains(&MountOption::AutoUnmount) {
            let _ = fusermount_child.wait_with_output();
        }
        return Err(err);
    }

    if !options.contains(&MountOption::AutoUnmount) {
        // Only close the socket, if auto unmount is not set.
        // fusermount will keep running until the socket is closed, if auto unmount is set
        drop(mem::take(&mut receive_socket));
        let output = fusermount_child.wait_with_output()?;
        debug!("fusermount: {}", String::from_utf8_lossy(&output.stdout));
        debug!("fusermount: {}", String::from_utf8_lossy(&output.stderr));
    } else {
        if let Some(mut stdout) = fusermount_child.stdout {
            let stdout_fd = stdout.as_raw_fd();
            // SAFETY: stdout_fd is a valid fd from the spawned child
            // process. F_GETFL/F_SETFL are standard fcntl ops on a live fd.
            // SAFETY: stdout_fd is a valid fd from the spawned child process.
            // F_GETFL/F_SETFL are standard fcntl ops on a live fd; O_NONBLOCK
            // is a valid status flag.
            unsafe {
                let mut flags = libc::fcntl(stdout_fd, libc::F_GETFL, 0);
                flags |= libc::O_NONBLOCK;
                libc::fcntl(stdout_fd, libc::F_SETFL, flags);
            }
            let mut buf = vec![0; 64 * 1024];
            if let Ok(len) = stdout.read(&mut buf) {
                debug!("fusermount: {}", String::from_utf8_lossy(&buf[..len]));
            }
        }
        if let Some(mut stderr) = fusermount_child.stderr {
            let stderr_fd = stderr.as_raw_fd();
            // SAFETY: stderr_fd is a valid fd from the child process.
            // F_GETFL/F_SETFL are safe fcntl ops on a live fd.
            // SAFETY: stderr_fd is a valid fd from the child process.
            // F_GETFL/F_SETFL are standard fcntl ops on a live fd; O_NONBLOCK
            // is a valid status flag.
            unsafe {
                let mut flags = libc::fcntl(stderr_fd, libc::F_GETFL, 0);
                flags |= libc::O_NONBLOCK;
                libc::fcntl(stderr_fd, libc::F_SETFL, flags);
            }
            let mut buf = vec![0; 64 * 1024];
            if let Ok(len) = stderr.read(&mut buf) {
                debug!("fusermount: {}", String::from_utf8_lossy(&buf[..len]));
            }
        }
    }

    // SAFETY: fcntl F_SETFD/FD_CLOEXEC sets close-on-exec on a valid open fd;
    // this is a standard POSIX operation with no UB risk.
    #[cfg(not(target_os = "linux"))]
    unsafe {
        libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }

    Ok((file, receive_socket))
}

#[cfg(target_os = "linux")]
fn apply_fuse_atime_remount(mountpoint: &OsStr, options: &[MountOption]) -> Result<(), io::Error> {
    let Some(flags) = atime_remount_flags(options) else {
        return Ok(());
    };
    let c_mountpoint = CString::new(mountpoint.as_bytes())
        .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("Invalid mountpoint: {e}")))?;

    // SAFETY: remounting uses a valid null-terminated mountpoint string.
    // For MS_REMOUNT, Linux ignores the null source, filesystem type, and data
    // pointers; flags are assembled from MS_* constants only.
    let result = unsafe {
        libc::mount(
            ptr::null::<libc::c_char>(),
            c_mountpoint.as_ptr(),
            ptr::null::<libc::c_char>(),
            flags,
            ptr::null::<libc::c_void>(),
        )
    };
    if result == -1 {
        let err = Error::last_os_error();
        Err(Error::new(
            err.kind(),
            format!("Error remounting FUSE atime policy at {mountpoint:?}: {err}"),
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn apply_fuse_atime_remount(
    _mountpoint: &OsStr,
    _options: &[MountOption],
) -> Result<(), io::Error> {
    Ok(())
}

// If returned option is none. Then fusermount binary should be tried
fn fuse_mount_sys(mountpoint: &OsStr, options: &[MountOption]) -> Result<Option<File>, Error> {
    let fuse_device_name = "/dev/fuse";

    #[cfg(target_os = "linux")]
    let mountpoint_mode = {
        // Only the mode is needed. Opening the target can block or invoke a
        // device handler if the pathname no longer names the original target.
        let target = std::fs::metadata(mountpoint)?;
        if !target.is_dir() && !target.is_file() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "FUSE mount target must be a directory or a regular file",
            ));
        }
        target.permissions().mode()
    };
    #[cfg(not(target_os = "linux"))]
    let mountpoint_mode = File::open(mountpoint)?.metadata()?.permissions().mode();

    // Auto unmount requests must be sent to fusermount binary
    assert!(!options.contains(&MountOption::AutoUnmount));

    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(fuse_device_name)
    {
        Ok(file) => file,
        Err(error) => {
            if error.kind() == ErrorKind::NotFound {
                error!("{} not found. Try 'modprobe fuse'", fuse_device_name);
            }
            return Err(error);
        }
    };
    assert!(
        file.as_raw_fd() > 2,
        "Conflict with stdin/stdout/stderr. fd={}",
        file.as_raw_fd()
    );

    let mut mount_options = format!(
        "fd={},rootmode={:o},user_id={},group_id={}",
        file.as_raw_fd(),
        mountpoint_mode,
        // SAFETY: getuid() is always safe; returns real UID with no
        // side effects or preconditions.
        unsafe { libc::getuid() },
        // SAFETY: getgid() is always safe; returns real GID with no
        // side effects or preconditions.
        unsafe { libc::getgid() }
    );

    for option in options
        .iter()
        .filter(|x| option_group(x) == MountOptionGroup::KernelOption)
    {
        mount_options.push(',');
        mount_options.push_str(&option_to_string(option));
    }

    let mut flags = 0;
    if !options.contains(&MountOption::Dev) {
        // Default to nodev
        #[cfg(target_os = "linux")]
        {
            flags |= libc::MS_NODEV;
        }
        #[cfg(target_os = "macos")]
        {
            flags |= libc::MNT_NODEV;
        }
    }
    if !options.contains(&MountOption::Suid) {
        // Default to nosuid
        #[cfg(target_os = "linux")]
        {
            flags |= libc::MS_NOSUID;
        }
        #[cfg(target_os = "macos")]
        {
            flags |= libc::MNT_NOSUID;
        }
    }
    for flag in options
        .iter()
        .filter(|x| option_group(x) == MountOptionGroup::KernelFlag)
    {
        flags |= option_to_flag(flag);
    }

    // Default name is "/dev/fuse", then use the subtype, and lastly prefer the name
    let mut source = fuse_device_name;
    if let Some(MountOption::Subtype(subtype)) = options
        .iter()
        .find(|x| matches!(**x, MountOption::Subtype(_)))
    {
        source = subtype;
    }
    if let Some(MountOption::FSName(name)) = options
        .iter()
        .find(|x| matches!(**x, MountOption::FSName(_)))
    {
        source = name;
    }

    let c_source = CString::new(source)
        .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("Invalid source: {e}")))?;
    let c_mountpoint = CString::new(mountpoint.as_bytes())
        .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("Invalid mountpoint: {e}")))?;

    // SAFETY: mount(2) is a C FFI call. All pointer arguments are valid
    // null-terminated C strings from CString values that live through the
    // call. flags is built from MS_* constants. The void pointer cast from
    // c_options.as_ptr() is valid per mount(2) API contract.
    // SAFETY: mount(2) is a C FFI call. All pointer args are valid null-
    // terminated C strings from CString values that live through the call.
    // flags is built from MS_* constants. The void pointer cast from
    // c_options.as_ptr() is valid per the mount(2) API contract.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            let c_options = CString::new(mount_options).map_err(|e| {
                Error::new(
                    ErrorKind::InvalidInput,
                    format!("Invalid mount options: {e}"),
                )
            })?;
            let c_type = CString::new("fuse")
                .map_err(|e| Error::new(ErrorKind::InvalidInput, format!("Invalid type: {e}")))?;
            libc::mount(
                c_source.as_ptr(),
                c_mountpoint.as_ptr(),
                c_type.as_ptr(),
                flags,
                c_options.as_ptr() as *const libc::c_void,
            )
        }
        #[cfg(target_os = "macos")]
        {
            let mut c_options = CString::new(mount_options).map_err(|e| {
                Error::new(
                    ErrorKind::InvalidInput,
                    format!("Invalid mount options: {e}"),
                )
            })?;
            libc::mount(
                c_source.as_ptr(),
                c_mountpoint.as_ptr(),
                flags,
                c_options.as_ptr() as *mut libc::c_void,
            )
        }
    };
    if result == -1 {
        let err = Error::last_os_error();
        if err.kind() == ErrorKind::PermissionDenied {
            return Ok(None); // Retry with fusermount
        } else {
            return Err(Error::new(
                err.kind(),
                format!("Error calling mount() at {mountpoint:?}: {err}"),
            ));
        }
    }

    if let Err(err) = apply_fuse_atime_remount(mountpoint, options) {
        fuse_unmount_pure(&c_mountpoint);
        return Err(err);
    }

    Ok(Some(file))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_the_helper_inherits_its_socket() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let path = format!("/proc/self/fd/{}", socket.as_raw_fd());
        let target = std::fs::read_link(&path).unwrap();
        let mut helper = Command::new("/bin/sh");
        helper.args(["-c", "exec readlink /proc/self/fd/\"$_FUSE_COMMFD\""]);
        let mut helper = with_fusermount_socket(helper, socket);

        let unrelated = Command::new("readlink").arg(path).output().unwrap();
        assert_ne!(
            unrelated.stdout.strip_suffix(b"\n"),
            Some(target.as_os_str().as_bytes())
        );
        let intended = helper.output().unwrap();
        assert!(intended.status.success());
        assert_eq!(
            intended.stdout.strip_suffix(b"\n"),
            Some(target.as_os_str().as_bytes())
        );
    }

    fn send_fusermount_reply(socket: &UnixStream, fds: &[std::os::fd::BorrowedFd<'_>]) {
        use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
        use std::io::IoSlice;

        let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
        let mut ancillary = SendAncillaryBuffer::new(&mut control);
        if !fds.is_empty() {
            assert!(ancillary.push(SendAncillaryMessage::ScmRights(fds)));
        }
        assert_eq!(
            sendmsg(
                socket,
                &[IoSlice::new(b"x")],
                &mut ancillary,
                SendFlags::empty()
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn fusermount_refuses_an_incomplete_reply() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        drop(sender);
        assert_eq!(
            receive_fusermount_message(&receiver).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        let (sender, receiver) = UnixStream::pair().unwrap();
        send_fusermount_reply(&sender, &[]);
        assert_eq!(
            receive_fusermount_message(&receiver).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn fusermount_closes_excess_descriptors_on_refusal() {
        use std::os::fd::AsFd;

        for count in [2, 8] {
            let (sender, receiver) = UnixStream::pair().unwrap();
            let (sent, peer) = UnixStream::pair().unwrap();
            send_fusermount_reply(&sender, &vec![sent.as_fd(); count]);
            drop(sent);
            assert_eq!(
                receive_fusermount_message(&receiver).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            // Every received copy must be closed, including on control truncation.
            peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            assert_eq!((&peer).read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn fusermount_channel_has_close_on_exec_at_receipt() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;

        let (sender, receiver) = UnixStream::pair().unwrap();
        let sent = tempfile::tempfile().unwrap();
        send_fusermount_reply(&sender, &[sent.as_fd()]);

        // Inspect at the receive boundary, before any mount setup can set the flag.
        let received = receive_fusermount_message(&receiver).unwrap();
        let (sent, received_meta) = (sent.metadata().unwrap(), received.metadata().unwrap());
        assert_eq!(
            (received_meta.dev(), received_meta.ino()),
            (sent.dev(), sent.ino())
        );
        // SAFETY: received owns a live fd; F_GETFD takes no third argument.
        let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD: {}", Error::last_os_error());
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
    }

    #[test]
    fn direct_mount_refuses_a_socket_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("socket");
        let _socket = std::os::unix::net::UnixListener::bind(&target).unwrap();
        let error = fuse_mount_sys(target.as_os_str(), &[]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }

    #[cfg(not(feature = "libfuse"))]
    #[test]
    fn direct_mount_accepts_a_regular_file_target() {
        if !Path::new("/dev/fuse").exists() {
            return;
        }
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let target = tmp.path().join("file");
        std::fs::write(&target, b"original bytes").unwrap();
        let Some(file) = fuse_mount_sys(target.as_os_str(), &[]).unwrap() else {
            eprintln!("direct /dev/fuse mount not permitted");
            return;
        };
        let mount = Mount {
            mountpoint: CString::new(target.as_os_str().as_bytes()).unwrap(),
            auto_unmount_socket: None,
            fuse_device: Arc::new(file),
        };
        let mounted = || {
            std::fs::read("/proc/self/mountinfo")
                .unwrap()
                .split(|&b| b == b'\n')
                .any(|line| {
                    line.split(|&b| b == b' ').nth(4) == Some(target.as_os_str().as_bytes())
                })
        };
        let attached = mounted();
        drop(mount);
        assert!(attached);
        assert!(!mounted());
        assert_eq!(std::fs::read(&target).unwrap(), b"original bytes");
    }

    #[test]
    fn atime_policy_options_set_linux_mount_flags() {
        assert_eq!(option_to_flag(&MountOption::Atime), libc::MS_STRICTATIME);
        assert_eq!(option_to_flag(&MountOption::Relatime), libc::MS_RELATIME);
        assert_eq!(
            option_to_flag(&MountOption::StrictAtime),
            libc::MS_STRICTATIME
        );
        assert_eq!(option_to_flag(&MountOption::NoAtime), libc::MS_NOATIME);
    }

    #[test]
    fn fusermount_options_forward_noatime_without_deferred_policies() {
        let options = [
            MountOption::FSName("tidefs".to_string()),
            MountOption::Atime,
            MountOption::Relatime,
            MountOption::StrictAtime,
            MountOption::NoAtime,
            MountOption::RO,
            MountOption::WritebackCache,
        ];

        let driver_options: Vec<String> = options
            .iter()
            .filter(|option| is_fusermount_mount_option(option))
            .map(option_to_string)
            .collect();

        assert_eq!(driver_options, ["fsname=tidefs", "noatime", "ro"]);
    }

    #[test]
    fn fuse_strictatime_remount_preserves_default_flags() {
        assert_eq!(
            atime_remount_flags(&[MountOption::StrictAtime]),
            Some(libc::MS_REMOUNT | libc::MS_NODEV | libc::MS_NOSUID | libc::MS_STRICTATIME)
        );
    }

    #[test]
    fn fuse_atime_remount_uses_strictatime_flag() {
        assert_eq!(
            atime_remount_flags(&[MountOption::Atime]),
            Some(libc::MS_REMOUNT | libc::MS_NODEV | libc::MS_NOSUID | libc::MS_STRICTATIME)
        );
    }

    #[test]
    fn noatime_needs_no_remount_unless_another_policy_requires_one() {
        use MountOption::{NoAtime, NoDirAtime, NoExec, RO};
        assert_eq!(atime_remount_flags(&[RO, NoAtime, NoExec]), None);
        assert_eq!(
            atime_remount_flags(&[RO, NoAtime, NoExec, NoDirAtime]),
            Some(
                libc::MS_REMOUNT
                    | libc::MS_RDONLY
                    | libc::MS_NODEV
                    | libc::MS_NOSUID
                    | libc::MS_NOEXEC
                    | libc::MS_NOATIME
                    | libc::MS_NODIRATIME
            )
        );
    }

    #[test]
    fn fuse_relatime_remount_preserves_default_flags() {
        assert_eq!(
            atime_remount_flags(&[MountOption::Relatime]),
            Some(libc::MS_REMOUNT | libc::MS_NODEV | libc::MS_NOSUID | libc::MS_RELATIME)
        );
    }
}
