// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Publish complete Linux volume provisioning bundles without replacing a name.

use super::{bad, private};
use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

// The parent is pinned before staging. Even a concurrent rename of an
// ancestor cannot redirect the private files or the final no-replace rename.
pub(super) fn private_dir(path: &Path) -> io::Result<File> {
    let dir = File::from(open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    if !private(&dir.metadata()?) {
        return Err(bad("expected an owner-only directory"));
    }
    Ok(dir)
}

pub(super) fn pinned_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

pub(super) fn publish(
    out: &Path,
    prefix: &str,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let (parent, name) = out
        .parent()
        .zip(out.file_name())
        .filter(|_| out.is_absolute())
        .ok_or_else(|| bad("output bundle must have a new absolute directory name"))?;
    let parent = private_dir(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(pinned_path(&parent))?;
    write(stage.path())?;
    File::open(stage.path())?.sync_all()?;
    renameat_with(
        &parent,
        stage.path().file_name().expect("temporary directory name"),
        &parent,
        name,
        RenameFlags::NOREPLACE,
    )?;
    let _ = stage.keep();
    parent.sync_all().map_err(|e| {
        io::Error::other(format!(
            "bundle was named but parent sync failed; inspect {} before retrying: {e}",
            out.display()
        ))
    })
}

pub(super) fn save(dir: &Path, name: &str, data: &[u8], mode: u32) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dir.join(name))?;
    f.write_all(data)?;
    f.sync_all()
}
