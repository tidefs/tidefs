// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux block admission for the dedicated clustered filesystem member.
use super::{
    DatasetId, Error, Layout, MemberFormat, MemberIdentity, MemberReader, BLOCK, FRAME_BYTES,
};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Seek, SeekFrom},
    os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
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
    let (file, layout) = claim(path, &candidate, writer)?;
    let reader = MemberReader::from_open_description(file, layout, expected, writer, None)?;
    if reader.format() != MemberFormat::AppendOnly {
        return Err(Error::UnsupportedBacking);
    }
    Ok(reader)
}

fn claim(path: &Path, candidate: &Metadata, writer: bool) -> Result<(File, Layout), Error> {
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
    Ok((file, layout))
}

impl MemberReader {
    /// Install the exact offline append-only seed image, preserving this
    /// member ID. Never overwrite nonblank media or create a voter journal.
    /// An interrupted install can leave an unusable, nonblank destination.
    pub fn install_filesystem_seed(
        source: &Path,
        target: &Path,
        member: MemberIdentity,
        dataset: DatasetId,
        expected: [u8; 32],
    ) -> Result<(), Error> {
        let source = Self::open(source, member)?;
        let view = source.recover_pool(0)?;
        if view.verified_filesystem_seed(dataset)? != expected {
            return Err(Error::FilesystemBindingMismatch);
        }
        let stamp = view.stamp();
        let candidate = fs::symlink_metadata(target)?;
        if !candidate.file_type().is_block_device() {
            return Err(Error::UnsupportedBacking);
        }
        let (file, layout) = claim(target, &candidate, true)?;
        if layout.size != source.layout.size {
            return Err(Error::InvalidCapacity);
        }

        let mut bytes = vec![0; 128 * 1024];
        let mut seen = vec![0; bytes.len()];
        for (offset, length) in extents(0, layout.size, bytes.len()) {
            file.read_exact_at(&mut seen[..length], offset)?;
            if seen[..length].iter().any(|&b| b != 0) {
                return Err(Error::SeedTargetNotBlank);
            }
        }

        // A previously cleared device must have stable zero labels before
        // we change any of its payload.
        file.sync_all()?;
        let backup = layout.backup();
        let block = FRAME_BYTES as u64;
        // Identity labels are the first frame of each label area. Copy all
        // other bytes (including root witnesses) before publishing either.
        let chunks = bytes.len();
        let payload =
            || extents(block, backup, chunks).chain(extents(backup + block, layout.size, chunks));
        for (offset, length) in payload() {
            source.file.read_exact_at(&mut bytes[..length], offset)?;
            if bytes[..length].iter().any(|&b| b != 0) {
                file.write_all_at(&bytes[..length], offset)?;
            }
        }
        file.sync_all()?;
        for (offset, length) in payload() {
            source.file.read_exact_at(&mut bytes[..length], offset)?;
            file.read_exact_at(&mut seen[..length], offset)?;
            if bytes[..length] != seen[..length] {
                return Err(Error::ReadbackMismatch);
            }
        }
        for offset in [backup, 0] {
            source
                .file
                .read_exact_at(&mut bytes[..FRAME_BYTES], offset)?;
            file.write_all_at(&bytes[..FRAME_BYTES], offset)?;
            file.sync_all()?;
            file.read_exact_at(&mut seen[..FRAME_BYTES], offset)?;
            if bytes[..FRAME_BYTES] != seen[..FRAME_BYTES] {
                return Err(Error::ReadbackMismatch);
            }
        }
        let installed = Self::from_open_description(file, layout, member, true, None)?;
        let checked = installed.recover_pool(0)?;
        if checked.stamp() != stamp || checked.verified_filesystem_seed(dataset)? != expected {
            return Err(Error::ReadbackMismatch);
        }
        Ok(())
    }
}

fn extents(start: u64, end: u64, chunks: usize) -> impl Iterator<Item = (u64, usize)> {
    (start..end)
        .step_by(chunks)
        .map(move |offset| (offset, (end - offset).min(chunks as u64) as usize))
}
