// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux block admission for the dedicated clustered filesystem member.
use super::{Error, Layout, MemberFormat, MemberIdentity, MemberReader, BLOCK};
use std::{
    fs::{self, OpenOptions},
    io::{self, Seek, SeekFrom},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) fn open(
    path: &Path,
    expected: MemberIdentity,
    writer: bool,
) -> Result<MemberReader, Error> {
    let candidate = fs::symlink_metadata(path)?;
    if !candidate.file_type().is_block_device() {
        return MemberReader::open_locked(path, expected, writer);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(writer)
        .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::EBUSY) => Error::MemberBusy,
            _ => Error::Io(e),
        })?;
    // Check geometry and identity on the same held descriptor, never by
    // reopening its name. Operator custody of parent paths is still required.
    let opened = file.metadata()?;
    if !opened.file_type().is_block_device() || opened.rdev() != candidate.rdev() {
        return Err(Error::UnsupportedBacking);
    }
    let logical = u64::from(rustix::fs::ioctl_blksszget(&file).map_err(io::Error::from)?);
    if logical == 0 || BLOCK % logical != 0 {
        return Err(Error::InvalidCapacity);
    }
    let layout = Layout::new((&file).seek(SeekFrom::End(0))?)?;
    let reader = MemberReader::from_open_description(file, layout, expected, writer, None)?;
    if reader.format() != MemberFormat::AppendOnly {
        return Err(Error::UnsupportedBacking);
    }
    Ok(reader)
}
