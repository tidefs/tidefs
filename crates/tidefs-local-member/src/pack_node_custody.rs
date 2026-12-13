// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Each byte of the sparse, operator-owned policy file represents one pack
//! page. A separate open description per pack holds its exclusive range.
use crate::{BLOCK, Error};
use rustix::fs::{FlockOperation, Mode, OFlags, ResolveFlags, flock, fstatfs, open, openat2};
use std::{fs::{File, Metadata}, io, os::unix::fs::MetadataExt};
use tidefs_linux_fsverity::ofd_range::{Reservation, try_reserve};

const PATH: &str = "/run/tidefs/cache-pack-pages";
const NAME: &str = "cache-pack-pages";
const FLAGS: OFlags = OFlags::CLOEXEC.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK);
const DIRECTORY: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY);
const MAX_PROBES: usize = 64;

pub(super) struct Budget {
    policy: File,
    admitted: Metadata,
}

impl Budget {
    pub(super) fn open() -> Result<Option<Self>, Error> {
        let Some(policy) = open_policy().map_err(policy_error)? else { return Ok(None) };
        let admitted = policy.metadata().map_err(policy_error)?;
        Ok(Some(Self { policy, admitted }))
    }

    pub(super) fn reserve(&self, bytes: u64) -> Result<File, Error> {
        let pages = bytes / BLOCK;
        debug_assert!(pages != 0 && bytes % BLOCK == 0);
        let limit = self.admitted.len();
        let Some(file) = open_policy().map_err(policy_error)? else {
            return Err(policy_error(io::Error::other("policy disappeared during attachment")).into());
        };
        let current = file.metadata().map_err(policy_error)?;
        let held = self.policy.metadata().map_err(policy_error)?;
        if identity(&current) != identity(&self.admitted) || identity(&held) != identity(&self.admitted) {
            return Err(policy_error(io::Error::other("policy inode or limit changed during attachment")).into());
        }
        let mut start = 0;
        for _ in 0..MAX_PROBES {
            if !include!("pack_node_custody_fits.in") {
                break;
            }
            match try_reserve(&file, start, pages).map_err(policy_error)? {
                Reservation::Held => return Ok(file),
                Reservation::Retry => (),
                Reservation::After(after) => start = after,
                Reservation::Blocked => break,
            }
        }
        // Fragmentation or a racing owner can conservatively cause a bypass.
        Err(Error::NodePackCustodyFull)
    }
}

fn open_policy() -> io::Result<Option<File>> {
    let run = File::from(open("/run", DIRECTORY | FLAGS, Mode::empty())?);
    trusted(&run.metadata()?, false)?;
    let Some(dir) = open_entry(&run, "tidefs", DIRECTORY)? else { return Ok(None) };
    trusted(&dir.metadata()?, false)?;
    let Some(file) = open_entry(&dir, NAME, OFlags::RDWR)? else { return Ok(None) };
    if fstatfs(&file)?.f_type as libc::c_long != libc::TMPFS_MAGIC {
        return Err(io::Error::other("expected a shared local tmpfs policy"));
    }
    flock(&file, FlockOperation::NonBlockingLockShared)?;
    trusted(&file.metadata()?, true)?;
    Ok(Some(file))
}

fn open_entry(parent: &File, name: &str, flags: OFlags) -> io::Result<Option<File>> {
    match openat2(parent, name, flags | FLAGS, Mode::empty(), ResolveFlags::NO_XDEV) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn trusted(meta: &Metadata, file: bool) -> io::Result<()> {
    if meta.uid() != 0 || meta.mode() & 0o022 != 0
        || (file && (!meta.is_file() || meta.nlink() != 1 || meta.len() > libc::off_t::MAX as u64))
    {
        return Err(io::Error::other("expected a root-owned policy without writable aliases"));
    }
    Ok(())
}

fn identity(meta: &Metadata) -> (u64, u64, u64) {
    (meta.dev(), meta.ino(), meta.len())
}

fn policy_error(error: io::Error) -> io::Error {
    io::Error::other(format!("auxiliary node custody {PATH}: {error}"))
}
