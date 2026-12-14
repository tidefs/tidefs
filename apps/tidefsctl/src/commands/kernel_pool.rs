// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Explicit owner routing: never fall back to the userspace Pool owner.
use std::{io, path::Path};

pub(super) const CONFLICTING_ACCESS_FLAGS: &str = "--read-only and --range-writes cannot be used together";

#[cfg(target_os = "linux")]
mod linux {
    use super::{io, Path};
    use rustix::{
        fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags},
        mount::{self, FsMountFlags, FsOpenFlags, MountAttrFlags, MoveMountFlags},
    };
    use std::{
        fs::File,
        io::Write,
        os::{fd::AsRawFd, unix::fs::FileTypeExt},
    };
    use tidefs_linux_fsverity::pool_control;
    use zeroize::Zeroizing;

    pub(super) fn import(pool: &str, member: &Path, writable: bool) -> io::Result<()> {
        let file = File::from(rustix::fs::open(
            member,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )?);
        if !file.metadata()?.file_type().is_block_device() {
            return Err(io::Error::other(
                "kernel Pool import requires one whole block device",
            ));
        }
        pool_control::import(pool, &file, writable)
    }

    pub(super) fn export(pool: &str) -> io::Result<()> {
        pool_control::export(pool)
    }

    pub(super) fn mount(target: &str, path: &Path, writable: bool) -> io::Result<()> {
        let original = rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW,
            rustix::fs::Mode::empty(),
        )?;
        let directory = format!("/proc/self/fd/{}", original.as_raw_fd());
        if std::fs::read_dir(directory)?.next().transpose()?.is_some() {
            return Err(io::Error::other(
                "kernel filesystem mountpoint must be empty",
            ));
        }
        let key =
            tidefs_local_filesystem::default_root_authentication_key().map_err(io::Error::other)?;
        let bytes = Zeroizing::new(key.as_bytes32());
        let mut sealed = File::from(memfd_create(
            "tidefs-mount-key",
            MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC,
        )?);
        sealed.write_all(bytes.as_slice())?;
        drop(bytes);
        fcntl_add_seals(
            &sealed,
            SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
        )?;
        let ctx = mount::fsopen("tidefs", FsOpenFlags::FSOPEN_CLOEXEC)?;
        if !writable {
            mount::fsconfig_set_flag(&ctx, "ro")?;
        }
        mount::fsconfig_set_flag(&ctx, "ordinary_owned")?;
        mount::fsconfig_set_string(&ctx, "ordinary_name", target)?;
        mount::fsconfig_set_fd(&ctx, "ordinary_key", &sealed)?;
        mount::fsconfig_create(&ctx)?;
        let attrs = if writable {
            MountAttrFlags::empty()
        } else {
            MountAttrFlags::MOUNT_ATTR_RDONLY
        };
        let detached = mount::fsmount(&ctx, FsMountFlags::FSMOUNT_CLOEXEC, attrs)?;
        // Attach to the same pinned directory rather than resolving the path again.
        mount::move_mount(
            &detached,
            "",
            &original,
            "",
            MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
        )?;
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod linux {
    use super::{io, Path};
    fn not_linux() -> io::Result<()> {
        Err(io::Error::other("kernel Pool requires Linux"))
    }
    pub(super) fn import(_: &str, _: &Path, _: bool) -> io::Result<()> {
        not_linux()
    }
    pub(super) fn export(_: &str) -> io::Result<()> {
        not_linux()
    }
    pub(super) fn mount(_: &str, _: &Path, _: bool) -> io::Result<()> {
        not_linux()
    }
}

pub(super) fn import(pool: &str, member: &Path, writable: bool) -> io::Result<()> {
    linux::import(pool, member, writable)
}
pub(super) fn export(pool: &str) -> io::Result<()> {
    linux::export(pool)
}
pub(super) fn mount(target: &str, path: &Path, writable: bool) -> io::Result<()> {
    linux::mount(target, path, writable)
}
