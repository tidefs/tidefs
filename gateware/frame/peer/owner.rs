// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Internal worker for a single preselected, locally owned card attachment.
//! No operator commands. Inherit the frame port on stdin and a private
//! bidirectional control socket on stdout. All diagnostics go to stderr.
#![forbid(unsafe_code)]

#[cfg(not(all(target_os = "linux", target_endian = "little")))]
fn main() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(all(target_os = "linux", target_endian = "little"))]
#[path = "owner/linux.rs"]
mod linux;

#[cfg(all(target_os = "linux", target_endian = "little"))]
fn main() -> std::io::Result<()> {
    linux::run()
}
